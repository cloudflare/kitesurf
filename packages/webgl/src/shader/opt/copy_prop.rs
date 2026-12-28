// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copy propagation: alias table, cross-block copies, and dead inits.

use super::*;

/// A register with no live copy alias.
pub(super) const NO_ALIAS: u16 = u16::MAX;

/// One register's live copy alias and the versions that keep it current.
#[derive(Clone, Copy)]
pub(super) struct AliasSlot {
    pub(super) src: u16,
    pub(super) src_ver: u32,
    pub(super) epoch: u32,
}

impl AliasSlot {
    pub(super) const EMPTY: Self = Self {
        src: NO_ALIAS,
        src_ver: 0,
        epoch: 0,
    };
}

/// Copy aliases for the current basic block, as flat per-register slots. Each slot records the
/// write version of its source and the block epoch, so a later write drops it in O(1) instead of
/// scanning every live alias. One table is reused by every `propagate_copies` call in a compile.
#[derive(Default)]
pub(super) struct AliasTable {
    pub(super) slots: Vec<AliasSlot>,
    pub(super) current_epoch: u32,
    /// Write version per register, bumped by every write.
    pub(super) ver: Vec<u32>,
    /// Slots written in the current epoch, so an empty table skips read rewriting.
    pub(super) active: usize,
}

impl AliasTable {
    /// Starts a fresh table generation without walking the slots.
    pub(super) fn reset(&mut self) {
        self.next_epoch();
    }

    /// Ends the current basic block without walking the table.
    pub(super) fn clear(&mut self) {
        self.next_epoch();
    }

    pub(super) fn next_epoch(&mut self) {
        if self.current_epoch == u32::MAX {
            self.slots.fill(AliasSlot::EMPTY);
            self.current_epoch = 1;
        } else {
            self.current_epoch += 1;
        }
        self.active = 0;
    }

    #[inline(always)]
    pub(super) fn has_active(&self) -> bool {
        self.active != 0
    }

    /// The copy source of `r`, while the copy still describes the live value.
    #[inline]
    pub(super) fn get(&self, r: u16) -> Option<u16> {
        let slot = *self.slots.get(r as usize)?;
        if slot.src == NO_ALIAS || slot.epoch != self.current_epoch {
            return None;
        }
        if slot.src_ver != self.ver.get(slot.src as usize).copied()? {
            return None;
        }
        Some(slot.src)
    }

    #[inline]
    pub(super) fn insert(&mut self, dst: u16, src: u16) {
        let i = dst as usize;
        if self.slots.len() <= i {
            self.slots.resize(i + 1, AliasSlot::EMPTY);
        }
        let src_idx = src as usize;
        if self.ver.len() <= src_idx {
            self.ver.resize(src_idx + 1, 0);
        }
        let was_active = self.slots[i].epoch == self.current_epoch && self.slots[i].src != NO_ALIAS;
        if !was_active {
            self.active += 1;
        }
        self.slots[i] = AliasSlot {
            src,
            src_ver: self.ver[src_idx],
            epoch: self.current_epoch,
        };
    }

    /// Records a write of `r`, which ends any copy into or out of it.
    #[inline]
    pub(super) fn write(&mut self, r: u16) {
        let i = r as usize;
        if self.ver.len() <= i {
            self.ver.resize(i + 1, 0);
        }
        self.ver[i] += 1;
        if let Some(slot) = self.slots.get_mut(i) {
            if slot.epoch == self.current_epoch && slot.src != NO_ALIAS {
                self.active -= 1;
            }
            slot.src = NO_ALIAS;
        }
    }
}

/// The contiguous base a `base..base + len` operand resolves to when every lane follows the copy
/// chain onto the next register, so a vector read can be rewritten as one contiguous range.
pub(super) fn contiguous_alias(alias: &AliasTable, base: u16, len: usize) -> Option<u16> {
    let mut first = None;
    for k in 0..len {
        let r = base.checked_add(k as u16)?;
        let target = alias.get(r).unwrap_or(r);
        match first {
            None => first = Some(target),
            Some(base0) if target != base0.checked_add(k as u16)? => return None,
            Some(_) => {}
        }
    }
    first
}

/// Maps one scalar read register through `alias`, reporting whether it changed.
#[inline]
pub(super) fn alias_scalar(alias: &AliasTable, r: &mut u16) -> bool {
    if let Some(src) = alias.get(*r) {
        *r = src;
        true
    } else {
        false
    }
}

/// Maps one contiguous read range through `alias`, refusing a result that starts inside the op's
/// own written range `write`.
#[inline]
pub(super) fn alias_range(
    alias: &AliasTable,
    base: &mut u16,
    len: usize,
    write: Option<u16>,
) -> bool {
    let Some(mapped) = contiguous_alias(alias, *base, len) else {
        return false;
    };
    if mapped == *base {
        return false;
    }
    let disjoint = match write {
        Some(dst) => {
            u32::from(mapped) >= u32::from(dst) || u32::from(mapped) + len as u32 <= u32::from(dst)
        }
        None => true,
    };
    if disjoint {
        *base = mapped;
        true
    } else {
        false
    }
}

impl Op {
    /// The written range base `alias_range` must keep read rewrites clear of, for the ops whose
    /// read ranges can collide with their own destination range.
    fn alias_write_base(&self) -> Option<u16> {
        match *self {
            Op::Dot3 { dst, .. }
            | Op::Cross3 { dst, .. }
            | Op::ArgDot3 { dst, .. }
            | Op::ReduceDot3 { dst, .. }
            | Op::Norm3 { dst, .. }
            | Op::Reflect3 { dst, .. }
            | Op::Smoothstep { dst, .. }
            | Op::VecMov { dst, .. }
            | Op::VecMaskedMov { dst, .. }
            | Op::VecUn { dst, .. }
            | Op::VecBinS { dst, .. }
            | Op::VecBin { dst, .. }
            | Op::VecFmaddS { dst, .. }
            | Op::VecMaskedFmaddS { dst, .. }
            | Op::VecFmsubS { dst, .. }
            | Op::VecFmadd { dst, .. }
            | Op::VecSelect { dst, .. }
            | Op::VecMixS { dst, .. }
            | Op::VecClampS { dst, .. } => Some(dst),
            _ => None,
        }
    }

    /// Rewrites this op's scalar and contiguous-range reads through `alias`, matching the two
    /// visitor passes `propagate_copies` runs in sequence without dispatching twice.
    #[inline(never)]
    pub(super) fn propagate_alias_reads(&mut self, alias: &AliasTable) -> bool {
        let write = self.alias_write_base();
        let mut changed = false;
        let mut visit = |role: RegRole, reg: &mut u16, len: u32| match role {
            RegRole::ReadScalar => changed |= alias_scalar(alias, reg),
            // A broadcast edge is a scalar read first, then a one-register range read.
            RegRole::ReadBroadcast => {
                changed |= alias_scalar(alias, reg);
                changed |= alias_range(alias, reg, 1, write);
            }
            RegRole::ReadRange => changed |= alias_range(alias, reg, len as usize, write),
            _ => {}
        };
        self.visit_regs_mut(&mut visit);
        changed
    }
}

/// Replaces reads of `dst` with `src` for `Mov { dst, src }` within each basic block, tracking
/// aliases until either side is overwritten. Range reads follow the chain only while their lanes
/// stay contiguous and never resolve below the op's own destination range, and dead-op elimination
/// drops any copy whose `dst` becomes unread.
#[inline(never)]
#[optimize(size)]
pub(super) fn propagate_copies(ops: &mut [Op], scratch: &mut Scratch) -> bool {
    // Only a `Mov`/`VecMov` can seed the alias table; without one no read is ever rewritten.
    let Scratch {
        alias,
        targets,
        control,
        ..
    } = scratch;
    let (has_targets, has_control, has_copy) = scan_targets_and_control(ops, targets, control);
    if !has_copy {
        return false;
    }
    alias.reset();
    let mut changed = false;

    for (i, op) in ops.iter_mut().enumerate() {
        if has_targets && targets[i] {
            alias.clear();
        }
        if alias.has_active() {
            changed |= op.propagate_alias_reads(&*alias);
        }
        if has_control && control[i] {
            alias.clear();
            continue;
        }
        let cur = *op;
        match cur {
            Op::Mov { dst, src } => {
                if alias.has_active() {
                    alias.write(dst);
                }
                if dst != src {
                    alias.insert(dst, src);
                }
            }
            Op::VecMov { count, dst, src } if !ranges_overlap(dst, src, u16::from(count)) => {
                if alias.has_active() {
                    for k in 0..u16::from(count) {
                        alias.write(dst.wrapping_add(k));
                    }
                }
                for k in 0..u16::from(count) {
                    let (d, s) = (dst.wrapping_add(k), src.wrapping_add(k));
                    if d != s {
                        alias.insert(d, s);
                    }
                }
            }
            _ => {
                if alias.has_active() {
                    macro_rules! one {
                        ($r:expr) => {
                            alias.write($r)
                        };
                    }
                    macro_rules! range {
                        ($b:expr, $n:expr) => {{
                            for k in 0..$n {
                                alias.write($b.wrapping_add(k as u16));
                            }
                        }};
                    }
                    op_writes!(&cur, one, range);
                }
            }
        }
    }
    changed
}

/// Flat must-analysis table: row `i` holds `words` bits for op `i`.
pub(super) struct MustReach {
    pub(super) words: usize,
    pub(super) data: Vec<u64>,
}

impl MustReach {
    pub(super) fn bit_set(&self, i: usize, bit: u32) -> bool {
        if self.words == 0 {
            return false;
        }
        let w = (bit / 64) as usize;
        self.data
            .get(i * self.words + w)
            .is_some_and(|word| word & (1u64 << (bit % 64)) != 0)
    }
}

/// Must-analysis over the control-flow graph of `ops`: bit `k` is set in `ins[i]` when every path
/// from the entry to op `i` has executed the op that raises bit `k` in `op_bits`, a list of
/// `(op index, bit)` pairs sorted by op index. The fallthrough edge is kept even for terminators,
/// which can only weaken the result.
#[optimize(size)]
pub(super) fn must_reach(ops: &[Op], op_bits: &[(u32, u32)], bits: u32) -> MustReach {
    let nodes = ops.len() + 1;
    let words = (bits as usize).div_ceil(64);
    let mut off = vec![0u32; nodes + 1];
    for (i, op) in ops.iter().enumerate() {
        off[i + 2] += 1;
        if let Some(target) = op.jump_target() {
            off[(target as usize).min(ops.len()) + 1] += 1;
        }
    }
    for i in 0..nodes {
        off[i + 1] += off[i];
    }
    let mut preds = vec![0u32; off[nodes] as usize];
    let mut cursor = off[..nodes].to_vec();
    for (i, op) in ops.iter().enumerate() {
        let node = i + 1;
        preds[cursor[node] as usize] = i as u32;
        cursor[node] += 1;
        if let Some(target) = op.jump_target() {
            let t = (target as usize).min(ops.len());
            preds[cursor[t] as usize] = i as u32;
            cursor[t] += 1;
        }
    }
    let mut ins = vec![u64::MAX; nodes * words];
    ins[..words].fill(0);
    let mut outs = vec![0u64; ops.len() * words];
    let mut next = vec![u64::MAX; words];
    let mut out = vec![0u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        let mut cursor_bits = 0usize;
        for i in 0..nodes {
            let row = i * words;
            if i > 0 {
                next.fill(u64::MAX);
                for &p in &preds[off[i] as usize..off[i + 1] as usize] {
                    let base = p as usize * words;
                    for (w, slot) in next.iter_mut().enumerate() {
                        *slot &= outs[base + w];
                    }
                }
                if next != ins[row..row + words] {
                    ins[row..row + words].copy_from_slice(&next);
                    changed = true;
                }
            }
            out.copy_from_slice(&ins[row..row + words]);
            while let Some(&(op, bit)) = op_bits.get(cursor_bits) {
                if op as usize != i {
                    break;
                }
                out[(bit / 64) as usize] |= 1u64 << (bit % 64);
                cursor_bits += 1;
            }
            if i < ops.len() {
                let orow = i * words;
                if out != outs[orow..orow + words] {
                    outs[orow..orow + words].copy_from_slice(&out);
                    changed = true;
                }
            }
        }
    }
    MustReach { words, data: ins }
}

/// Drops `const_inits`/`uniform_inits` entries no op reads. The read set also includes the whole
/// base range of `LoadRegIndexed`/`StoreRegIndexed`, so indexed arrays stay live, and the uniform
/// reflection is untouched: only the per-draw register copy shrinks.
#[inline(never)]
pub(super) fn prune_dead_inits(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if shader.const_inits.is_empty() && shader.uniform_inits.is_empty() {
        return;
    }
    let n = shader.num_regs;
    let live = &mut scratch.ok;
    live.clear();
    live.resize(n, false);
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        mark_reads(op, &mut live[..], true);
    }
    let keep = |r: u16| live.get(r as usize).copied().unwrap_or(true);
    shader.const_inits.retain(|&(r, _)| keep(r));
    shader.uniform_inits.retain(|&(r, _)| keep(r));
}
