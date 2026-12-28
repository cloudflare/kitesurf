// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reused compile scratch buffers and uniform-span analysis/emission.

use super::*;

/// Most `u64` words the span dataflow may hold, which is 8 MiB.
const MAX_UNIFORM_STATE_WORDS: usize = 1 << 20;

/// Buffers the passes reuse across one compile. Each pass resets the buffer it borrows, so a
/// shader that runs thirty passes allocates one register-sized table instead of thirty and
/// `dlmalloc` keeps fewer freed chunks live in the wasm heap.
#[derive(Default)]
pub(super) struct Scratch {
    pub(super) alias: AliasTable,
    pub(super) ver: Vec<u32>,
    pub(super) refs: RegRefs,
    /// Index tables the final lowering passes reuse, so a shader pays no fresh allocation for them.
    pub(super) targets: Vec<bool>,
    pub(super) control: Vec<bool>,
    pub(super) leader: Vec<bool>,
    pub(super) block_of: Vec<usize>,
    pub(super) blocks: Vec<(usize, usize)>,
    pub(super) ok: Vec<bool>,
    pub(super) spans: Vec<(usize, usize)>,
    pub(super) remap: Vec<u32>,
    pub(super) reads: Vec<u32>,
    pub(super) write_counts: Vec<u32>,
    pub(super) cse: FxHashMap<CseKey, CseEntry>,
    /// Copy propagation's write list and the branch sweep's per-register tables. A sweep over a
    /// few thousand ops rebuilds these once per pass, so a fresh zeroed `Vec` per pass costs more
    /// than the work the table is for.
    pub(super) writes_buf: Vec<u16>,
    pub(super) written: Vec<bool>,
    pub(super) immutable: RegMap<u32>,
    pub(super) overrides: RegMap<Option<u32>>,
    /// Registers the branch sweep currently holds an override for, so a block boundary resets
    /// only those instead of filling the whole register-sized table.
    pub(super) touched: Vec<u16>,
    pub(super) branches: Vec<ConstantBranch>,
    pub(super) const_fold: ConstFold,
    /// Constant-tuple canonicalization tables, reused across its three calls per compile.
    pub(super) const_preferred: FxHashMap<ConstTuple, u16>,
    pub(super) const_seen: FxHashSet<ConstTuple>,
    pub(super) const_protected: FxHashSet<ConstTuple>,
    pub(super) const_canonical: FxHashMap<ConstTuple, u16>,
    pub(super) const_scalar_preferred: FxHashMap<u32, u16>,
    pub(super) const_scalar_canonical: FxHashMap<u32, u16>,
    pub(super) const_keys: Vec<ConstTuple>,
    pub(super) const_placed: Vec<(u16, ConstTuple)>,
    pub(super) const_created: Vec<(u16, f32)>,
}

/// Ops a `UniformSpan` may batch: pure, lane-wise ALU/math with no side effects. Control flow,
/// loads, samples, derivatives and masked writes are excluded by construction.
pub(super) fn span_op_eligible(op: &Op) -> bool {
    matches!(
        op,
        Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::Div { .. }
            | Op::MulAdd { .. }
            | Op::Min { .. }
            | Op::Max { .. }
            | Op::Mov { .. }
            | Op::Neg { .. }
            | Op::Abs { .. }
            | Op::Floor { .. }
            | Op::Fract { .. }
            | Op::Sqrt { .. }
            | Op::Rsqrt { .. }
            | Op::Sin { .. }
            | Op::Cos { .. }
            | Op::SinCos { .. }
            | Op::Exp { .. }
            | Op::Exp2 { .. }
            | Op::Log { .. }
            | Op::Log2 { .. }
            | Op::Pow { .. }
            | Op::VecMov { .. }
            | Op::VecBin { .. }
            | Op::VecBinS { .. }
            | Op::VecUn { .. }
            | Op::VecFmadd { .. }
            | Op::VecFmaddS { .. }
            | Op::VecFmsubS { .. }
            | Op::VecMixS { .. }
            | Op::VecClampS { .. }
            | Op::Dot3 { .. }
            | Op::LoadConst { .. }
            | Op::Lt { .. }
            | Op::Le { .. }
            | Op::Gt { .. }
            | Op::Ge { .. }
            | Op::Eq { .. }
            | Op::Ne { .. }
            | Op::IntBin { .. }
            | Op::IntUn { .. }
    )
}

/// Ops that keep a register uniform when every input is uniform; a superset of the span set.
/// Masked forms qualify only under a uniform mask (the VM guards the scalar path on an all-live
/// batch), where they write every lane or none.
pub(super) fn uniform_preserving(op: &Op) -> bool {
    span_op_eligible(op)
        || matches!(
            op,
            Op::IntBin { .. }
                | Op::IntUn { .. }
                | Op::Select { .. }
                | Op::MaskedMov { .. }
                | Op::MaskedAdd { .. }
                | Op::MaskedSub { .. }
                | Op::MaskedMul { .. }
                | Op::MaskedMulAdd { .. }
                | Op::MaskedClearIf { .. }
        )
}

/// True when a masked write keeps the destination uniform: the old value must be uniform too.
pub(super) fn masked_reads_dst(op: &Op) -> bool {
    matches!(
        op,
        Op::MaskedMov { .. }
            | Op::MaskedAdd { .. }
            | Op::MaskedSub { .. }
            | Op::MaskedMul { .. }
            | Op::MaskedMulAdd { .. }
            | Op::MaskedClearIf { .. }
    )
}

/// Uniformity of the enclosing branch stack, packed one bit per mask depth: bit `d` is set when
/// every branch/loop condition up to depth `d` is uniform across the 16 lanes.
#[derive(Clone, Copy)]
pub(super) struct UniformBranch {
    pub(super) mask: u128,
    pub(super) depth: u8,
}

impl UniformBranch {
    pub(super) const ENTRY: Self = Self { mask: 1, depth: 1 };

    #[inline(always)]
    pub(super) fn top(&self) -> bool {
        self.depth == 0 || (self.mask >> (self.depth - 1)) & 1 != 0
    }

    #[inline(always)]
    pub(super) fn push(&mut self, uniform: bool) {
        let d = u32::from(self.depth);
        let bit = u128::from(uniform);
        self.mask = (self.mask & !(1u128 << d)) | (bit << d);
        self.depth += 1;
    }

    #[inline(always)]
    pub(super) fn pop(&mut self) {
        if self.depth > 1 {
            self.depth -= 1;
            self.mask &= !(1u128 << self.depth);
        }
    }
}

/// Advances the uniformity state over `ops`, writing each op's span eligibility into `ok`.
pub(super) fn uniform_scan(
    ops: &[Op],
    regs: &mut [bool],
    branch: &mut UniformBranch,
    mut ok: Option<&mut [bool]>,
) {
    for (i, op) in ops.iter().enumerate() {
        let parent = branch.top();
        match op {
            Op::MaskPush { cond, .. } | Op::LoopPush { cond, .. } => {
                let uniform = regs.get(*cond as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::IfCmp { a, b, .. } | Op::LoopLt { a, b, .. } => {
                let uniform = regs.get(*a as usize).copied().unwrap_or(false)
                    && regs.get(*b as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            // The exit gates also AND a running flag, so a non-uniform flag taints the mask.
            Op::ExitIf { cond, flag, .. } => {
                let uniform = regs.get(*cond as usize).copied().unwrap_or(false)
                    && regs.get(*flag as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::ExitIfCmp { a, b, flag, .. } => {
                let uniform = regs.get(*a as usize).copied().unwrap_or(false)
                    && regs.get(*b as usize).copied().unwrap_or(false)
                    && regs.get(*flag as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::LoopLtAnd { a, b, flag, .. } => {
                let uniform = regs.get(*a as usize).copied().unwrap_or(false)
                    && regs.get(*b as usize).copied().unwrap_or(false)
                    && regs.get(*flag as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::MaskElse { .. } => {}
            Op::MaskPop | Op::LoopEnd { .. } if branch.depth > 1 => {
                branch.pop();
            }
            _ => {}
        }
        if let Some(slot) = ok.as_deref_mut() {
            slot[i] = branch.top() && span_op_eligible(op) && op.all_reads_in(regs);
        }
        let keep = branch.top() && uniform_preserving(op) && op.all_reads_in(regs) && {
            if masked_reads_dst(op) {
                let mut writes = SmallRegs::new();
                writes.collect_from(op, true);
                let uniform = writes
                    .iter()
                    .all(|r| regs.get(r as usize).copied().unwrap_or(false));
                uniform
            } else {
                true
            }
        };
        op.mark_writes_into(regs, keep);
    }
}

/// Inserts `Op::UniformSpan` over maximal runs of `>= 3` statically uniform ALU/math ops inside a
/// loop body. The pass runs after allocation and vectorization, so no later pass moves the ops.
#[inline(never)]
#[optimize(size)]
pub(super) fn emit_uniform_spans(shader: &mut CompiledShader, scratch: &mut Scratch) {
    let len = shader.ops.len();
    if len < 4 || shader.num_regs == 0 {
        return;
    }
    // Spans only pay off inside a loop body; a straight-line shader skips the dataflow entirely.
    if !shader.ops.iter().any(|op| {
        matches!(
            op,
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. }
        )
    }) {
        return;
    }
    // 1. Leaders and blocks, so the uniformity state can be solved per program point.
    let leader = &mut scratch.leader;
    leader.clear();
    leader.resize(len + 1, false);
    leader[0] = true;
    for (i, op) in shader.ops.iter().enumerate() {
        if let Some(t) = op.jump_target() {
            if (t as usize) < len {
                leader[t as usize] = true;
            }
            if i + 1 < len {
                leader[i + 1] = true;
            }
        }
        if matches!(op, Op::ReturnVec4 { .. }) && i + 1 < len {
            leader[i + 1] = true;
        }
    }
    let block_of = &mut scratch.block_of;
    block_of.clear();
    block_of.resize(len, 0);
    let blocks = &mut scratch.blocks;
    blocks.clear();
    let mut i = 0;
    while i < len {
        let start = i;
        let mut end = i + 1;
        while end < len && !leader[end] {
            end += 1;
        }
        for slot in &mut block_of[start..end] {
            *slot = blocks.len();
        }
        blocks.push((start, end));
        i = end;
    }

    // 2. Greatest fixed point: constants, uniforms and setup outputs start uniform; every write
    //    that is not a uniform-preserving op over uniform reads under uniform conditions clears it.
    let words = shader.num_regs.div_ceil(64);
    // The table is quadratic in the shader size, so a huge shader runs without spans instead.
    if blocks.len().saturating_mul(words) > MAX_UNIFORM_STATE_WORDS {
        return;
    }
    let mut regs = vec![false; shader.num_regs];
    for &(r, _) in &shader.const_inits {
        set_flag(&mut regs, r, true);
    }
    for &(r, _) in &shader.uniform_inits {
        set_flag(&mut regs, r, true);
    }
    for op in &shader.setup_ops {
        mark_writes(op, &mut regs, true);
    }
    let mut states = vec![0u64; blocks.len() * words];
    let mut branch_masks = vec![0u128; blocks.len()];
    let mut branch_depths = vec![0u8; blocks.len()];
    for (r, &uniform) in regs.iter().enumerate() {
        if uniform {
            states[r >> 6] |= 1u64 << (r & 63);
        }
    }
    branch_masks[0] = UniformBranch::ENTRY.mask;
    branch_depths[0] = UniformBranch::ENTRY.depth;
    let mut work = vec![0usize];
    let mut next_work = 0usize;
    let mut cand = vec![0u64; words];
    while next_work < work.len() {
        let b = work[next_work];
        next_work += 1;
        let base = b * words;
        for (r, slot) in regs.iter_mut().enumerate() {
            *slot = (states[base + (r >> 6)] >> (r & 63)) & 1 != 0;
        }
        let mut branch = UniformBranch {
            mask: branch_masks[b],
            depth: branch_depths[b],
        };
        let (start, end) = blocks[b];
        uniform_scan(&shader.ops[start..end], &mut regs, &mut branch, None);
        cand.fill(0);
        for (r, &uniform) in regs.iter().enumerate() {
            if uniform {
                cand[r >> 6] |= 1u64 << (r & 63);
            }
        }
        let last = shader.ops[end - 1];
        let mut succ = [None; 2];
        if let Some(t) = last.jump_target() {
            if (t as usize) < len {
                succ[0] = Some(block_of[t as usize]);
            }
            if !matches!(last, Op::Jump { .. } | Op::LoopEnd { .. }) && end < len {
                succ[1] = Some(block_of[end]);
            }
        } else if !matches!(last, Op::ReturnVec4 { .. }) && end < len {
            succ[0] = Some(block_of[end]);
        }
        for s in succ.into_iter().flatten() {
            let sbase = s * words;
            if branch_depths[s] == 0 {
                states[sbase..sbase + words].copy_from_slice(&cand);
                branch_masks[s] = branch.mask;
                branch_depths[s] = branch.depth;
                work.push(s);
                continue;
            }
            if branch_depths[s] != branch.depth {
                continue;
            }
            let mut changed = false;
            let merged_mask = branch_masks[s] & branch.mask;
            if merged_mask != branch_masks[s] {
                branch_masks[s] = merged_mask;
                changed = true;
            }
            for (w, &word) in cand.iter().enumerate() {
                let slot = &mut states[sbase + w];
                let merged = *slot & word;
                if merged != *slot {
                    *slot = merged;
                    changed = true;
                }
            }
            if changed {
                work.push(s);
            }
        }
    }

    // 3. Record which ops are uniform in their own block.
    let ok = &mut scratch.ok;
    ok.clear();
    ok.resize(len, false);
    for (b, &(start, end)) in blocks.iter().enumerate() {
        if branch_depths[b] == 0 {
            continue;
        }
        let base = b * words;
        for (r, slot) in regs.iter_mut().enumerate() {
            *slot = (states[base + (r >> 6)] >> (r & 63)) & 1 != 0;
        }
        let mut branch = UniformBranch {
            mask: branch_masks[b],
            depth: branch_depths[b],
        };
        uniform_scan(
            &shader.ops[start..end],
            &mut regs,
            &mut branch,
            Some(&mut ok[start..end]),
        );
    }

    // 4. Maximal eligible runs inside a loop body, with no jump target inside the run.
    fill_jump_targets(&shader.ops, &mut scratch.targets);
    let targets = &scratch.targets;
    let spans = &mut scratch.spans;
    spans.clear();
    for h in 0..len {
        if !matches!(
            shader.ops[h],
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. }
        ) {
            continue;
        }
        let Some(exit) = shader.ops[h].jump_target() else {
            continue;
        };
        let exit = (exit as usize).min(len);
        // An unfused `LoopPush` evaluates its condition before `h`, so its `LoopEnd` jumps to
        // `target <= h`; any inner loop starts after `h` and jumps to `target > h`.
        let Some(end) = (h + 1..exit)
            .rev()
            .find(|&j| matches!(shader.ops[j], Op::LoopEnd { target } if target as usize <= h))
        else {
            continue;
        };
        let mut at = h + 1;
        while at < end {
            if !ok[at] {
                at += 1;
                continue;
            }
            let start = at;
            while at < end && ok[at] && (at == start || !targets[at]) {
                at += 1;
            }
            if at - start >= 3 {
                spans.push((start, at - start));
            }
        }
    }
    if spans.is_empty() {
        return;
    }
    spans.sort_unstable();
    spans.dedup();

    // 5. Insert the markers, remapping every jump target onto the marker that now heads its op.
    let mut out = Vec::with_capacity(len + spans.len());
    let mut remap = std::mem::take(&mut scratch.remap);
    remap.clear();
    remap.resize(len + 1, 0);
    let mut next_span = 0;
    for (i, &op) in shader.ops.iter().enumerate() {
        remap[i] = out.len() as u32;
        if spans.get(next_span).is_some_and(|&(s, _)| s == i) {
            let (_, l) = spans[next_span];
            next_span += 1;
            out.push(Op::UniformSpan { len: l as u16 });
        }
        out.push(op);
    }
    remap[len] = out.len() as u32;
    remap_targets(&mut out, &remap);
    scratch.remap = remap;
    shader.ops = out;
}
