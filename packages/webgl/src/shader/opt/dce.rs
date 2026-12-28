// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dead-op elimination, liveness, dead stores/writes/outputs, and stage transfer packing.

use super::*;

/// Removes non-root ops whose written registers are never read. One backward sweep over the read
/// relation replaces a whole-stream rescan per dropped chain link, so a dead chain collapses at
/// once instead of one op per pass.
#[inline(never)]
pub(super) fn eliminate_dead_ops(ops: Vec<Op>, num_regs: usize, refs: &mut RegRefs) -> Vec<Op> {
    liveness(ops.as_slice(), num_regs, refs);
    if refs.keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &refs.keep)
}

/// Registers some surviving op reads, transitively: the closure from every op dead-op
/// elimination must keep. The linker uses it to tell a varying the fragment body reads from one
/// only dead code touches, since every `in` declaration emits its loads.
#[inline(never)]
pub fn live_registers(ops: &[Op], num_regs: usize) -> Vec<bool> {
    let mut refs = RegRefs::default();
    liveness(ops, num_regs, &mut refs);
    refs.live
}

/// Fills `refs.live` with every register a surviving op reads and `refs.keep` with every op that
/// survives, reusing the buffers across calls.
#[optimize(size)]
pub(super) fn liveness(ops: &[Op], num_regs: usize, refs: &mut RegRefs) {
    let RegRefs {
        writes_any,
        write_ops,
        write_next,
        write_head,
        live,
        keep,
        queue,
        ..
    } = refs;
    writes_any.clear();
    writes_any.resize(ops.len(), false);
    write_ops.clear();
    write_next.clear();
    write_head.clear();
    write_head.resize(num_regs, u32::MAX);
    for (i, op) in ops.iter().enumerate() {
        let mut wrote = 0u32;
        macro_rules! one {
            ($r:expr) => {{
                wrote += 1;
                let idx = write_ops.len() as u32;
                write_ops.push(i as u32);
                match write_head.get_mut($r as usize) {
                    Some(head) => {
                        write_next.push(*head);
                        *head = idx;
                    }
                    None => write_next.push(u32::MAX),
                }
            }};
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {{
                wrote += 1;
                for k in 0..$n {
                    let idx = write_ops.len() as u32;
                    write_ops.push(i as u32);
                    match write_head.get_mut($b.wrapping_add(k as u16) as usize) {
                        Some(head) => {
                            write_next.push(*head);
                            *head = idx;
                        }
                        None => write_next.push(u32::MAX),
                    }
                }
            }};
        }
        op_writes!(op, one, range);
        writes_any[i] = wrote != 0;
    }
    live.clear();
    live.resize(num_regs, false);
    keep.clear();
    keep.resize(ops.len(), false);
    queue.clear();
    for i in 0..ops.len() {
        if !writes_any[i] || ops[i].is_writing_root() {
            mark_op_live(i, ops, live, keep, queue);
        }
    }
    while let Some(r) = queue.pop() {
        let mut node = write_head.get(r as usize).copied().unwrap_or(u32::MAX);
        while node != u32::MAX {
            let i = write_ops[node as usize] as usize;
            if !keep[i] {
                mark_op_live(i, ops, live, keep, queue);
            }
            node = write_next[node as usize];
        }
    }
}

/// Keeps op `i` and marks every register it reads live, queuing each newly live register.
pub(super) fn mark_op_live(
    i: usize,
    ops: &[Op],
    live: &mut [bool],
    keep: &mut [bool],
    queue: &mut Vec<u16>,
) {
    keep[i] = true;
    ops[i].mark_live_reads(live, queue);
}

/// Ops that end a straight-line block for dead-store elimination.
pub(super) fn is_dead_store_barrier(op: &Op) -> bool {
    op.is_control()
        || matches!(
            op,
            Op::Discard
                | Op::ReturnVec4 { .. }
                | Op::StoreOutput { .. }
                | Op::StoreRegIndexed { .. }
        )
}

/// Drops unmasked pure ops whose every destination is unconditionally overwritten later in the
/// same straight-line block, so no read can observe the dropped value.
#[inline(never)]
#[optimize(size)]
pub(super) fn eliminate_dead_stores(
    ops: Vec<Op>,
    num_regs: usize,
    scratch: &mut Scratch,
) -> Vec<Op> {
    if ops.is_empty() {
        return ops;
    }
    let Scratch {
        targets,
        block_of,
        leader,
        written,
        writes_buf,
        ..
    } = scratch;
    fill_jump_targets(&ops, targets);
    block_of.clear();
    block_of.resize(ops.len(), 0);
    let mut id = 0usize;
    for i in 0..ops.len() {
        if i > 0 && (targets[i] || is_dead_store_barrier(&ops[i - 1])) {
            id += 1;
        }
        block_of[i] = id;
    }
    written.clear();
    written.resize(num_regs, false);
    leader.clear();
    leader.resize(ops.len(), true);
    let mut current = usize::MAX;
    for i in (0..ops.len()).rev() {
        if block_of[i] != current {
            written.fill(false);
            current = block_of[i];
        }
        let op = ops[i];
        if is_dead_store_barrier(&op) {
            continue;
        }
        writes_buf.clear();
        op.collect_writes(writes_buf);
        let masked = !op.writes_all_lanes();
        let all_dead = !writes_buf.is_empty()
            && writes_buf
                .iter()
                .all(|&r| written.get(r as usize).copied().unwrap_or(false));
        if !op.is_root() && !masked && all_dead {
            leader[i] = false;
            continue;
        }
        if masked {
            for &r in writes_buf.iter() {
                set_flag(written, r, false);
            }
        } else {
            for &r in writes_buf.iter() {
                set_flag(written, r, true);
            }
        }
        mark_reads(&op, written, false);
    }
    if leader.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, leader.as_slice())
}

/// Drops unmasked pure ops in a straight-line stream whose written registers are never read
/// afterwards. Branch-free shaders have no cross-block live-out, so one backward sweep over the
/// stream proves each write dead; a conservative global liveness keeps any writer of a register
/// that is live anywhere, which leaves dead writes into reused registers behind.
#[inline(never)]
pub(super) fn eliminate_dead_writes(ops: Vec<Op>, num_regs: usize) -> Vec<Op> {
    if ops.is_empty()
        || ops
            .iter()
            .any(|op| op.is_control() && !matches!(op, Op::ReturnVec4 { .. }))
    {
        return ops;
    }
    let mut live = vec![false; num_regs];
    let mut keep = vec![true; ops.len()];
    let mut writes = Vec::new();
    for i in (0..ops.len()).rev() {
        let op = ops[i];
        let root = op.is_root() || op.is_writing_root();
        writes.clear();
        op.collect_writes(&mut writes);
        let all_lanes = op.writes_all_lanes();
        if !root
            && all_lanes
            && !writes.is_empty()
            && !matches!(op, Op::UniformSpan { .. })
            && writes
                .iter()
                .all(|&r| !live.get(r as usize).copied().unwrap_or(true))
        {
            keep[i] = false;
            continue;
        }
        if all_lanes {
            op.mark_writes_into(&mut live, false);
        } else {
            // A masked write keeps inactive lanes, so the old destination stays live.
            op.mark_writes_into(&mut live, true);
        }
        op.mark_reads_into(&mut live, true);
    }
    if keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &keep)
}

/// Drops a vertex `StoreOutput` that a later store to the same slot in the same straight-line
/// block overwrites unconditionally. Fragment stores are lane-masked, so an inactive lane would
/// keep the earlier value; only the vertex stage can retire one. Control ops end a block, so a
/// store before an early return or inside a branch is never dropped.
#[inline(never)]
pub(super) fn eliminate_dead_output_stores(ops: Vec<Op>, stage: ShaderStage) -> Vec<Op> {
    if stage != ShaderStage::Vertex || ops.is_empty() {
        return ops;
    }
    let blocks = block_ids(&ops);
    let max_slot = ops
        .iter()
        .filter_map(|op| match *op {
            Op::StoreOutput { slot, .. } => Some(slot as usize),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let mut seen = vec![false; max_slot + 1];
    let mut keep = vec![true; ops.len()];
    let mut current = u32::MAX;
    for i in (0..ops.len()).rev() {
        if blocks[i] != current {
            seen.fill(false);
            current = blocks[i];
        }
        let Op::StoreOutput { slot, .. } = ops[i] else {
            continue;
        };
        let slot = slot as usize;
        if seen[slot] {
            keep[i] = false;
        } else {
            seen[slot] = true;
        }
    }
    if keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &keep)
}

/// One packed stage transfer when `run` is a `LoadInput`/`StoreOutput` run of 2..=4 ops whose
/// destinations and slots both advance by one. The caller guarantees no jump enters the run.
pub(super) fn try_pack_transfer(run: &[Op], num_regs: usize) -> Option<Op> {
    let count = run.len() as u8;
    let (base, slot0) = match run[0] {
        Op::LoadInput { dst, slot } => (dst, slot),
        Op::StoreOutput { src, slot } => (src, slot),
        _ => return None,
    };
    let load = matches!(run[0], Op::LoadInput { .. });
    for (k, op) in run.iter().enumerate().skip(1) {
        let (reg, slot) = match *op {
            Op::LoadInput { dst, slot } if load => (dst, slot),
            Op::StoreOutput { src, slot } if !load => (src, slot),
            _ => return None,
        };
        if reg != base.checked_add(k as u16)? || slot != slot0.checked_add(k as u16)? {
            return None;
        }
    }
    if usize::from(base) + run.len() > num_regs {
        return None;
    }
    Some(if load {
        Op::VecLoadInput {
            dst: base,
            slot: slot0,
            count,
        }
    } else {
        Op::VecStoreOutput {
            src: base,
            slot: slot0,
            count,
        }
    })
}

/// Coalesces adjacent stage transfers of 4, 3, or 2 ops, refusing any run a jump enters.
#[inline(never)]
#[optimize(size)]
pub(super) fn pack_transfer_runs(ops: Vec<Op>, num_regs: usize) -> Vec<Op> {
    let has_run = ops.windows(2).any(|w| {
        matches!(
            (w[0], w[1]),
            (Op::LoadInput { .. }, Op::LoadInput { .. })
                | (Op::StoreOutput { .. }, Op::StoreOutput { .. })
        )
    });
    if !has_run {
        return ops;
    }
    let targets = collect_jump_targets(&ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        let mut packed = None;
        for width in [4usize, 3, 2] {
            let end = i + width;
            if end <= ops.len() && !targets[i + 1..end].contains(&true) {
                if let Some(op) = try_pack_transfer(&ops[i..end], num_regs) {
                    packed = Some((end, op));
                    break;
                }
            }
        }
        if let Some((end, op)) = packed {
            for slot in &mut remap[i + 1..end] {
                *slot = out.len() as u32;
            }
            out.push(op);
            i = end;
        } else {
            out.push(ops[i]);
            i += 1;
        }
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}

/// Drops overwritten vertex stores, then packs adjacent loads and stores into vec forms.
#[inline(never)]
pub(super) fn pack_stage_transfers(shader: &mut CompiledShader) {
    let ops = eliminate_dead_output_stores(std::mem::take(&mut shader.ops), shader.stage);
    shader.ops = pack_transfer_runs(ops, shader.num_regs);
}
