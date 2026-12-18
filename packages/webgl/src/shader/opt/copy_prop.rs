// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copy propagation: alias table, cross-block copies, single-definition copies, and dead inits.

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
    /// Rewrites this op's scalar and contiguous-range reads through `alias`, matching the two
    /// visitor passes `propagate_copies` runs in sequence without dispatching twice.
    #[inline(never)]
    pub(super) fn propagate_alias_reads(&mut self, alias: &AliasTable) -> bool {
        let mut changed = false;
        match self {
            Op::StoreOutput { src, .. }
            | Op::Mov { src, .. }
            | Op::Neg { src, .. }
            | Op::Not { src, .. }
            | Op::Sin { src, .. }
            | Op::Cos { src, .. }
            | Op::SinCos { src, .. }
            | Op::Tan { src, .. }
            | Op::Asin { src, .. }
            | Op::Acos { src, .. }
            | Op::Atan { src, .. }
            | Op::Sinh { src, .. }
            | Op::Cosh { src, .. }
            | Op::Tanh { src, .. }
            | Op::Sqrt { src, .. }
            | Op::Rsqrt { src, .. }
            | Op::Abs { src, .. }
            | Op::Floor { src, .. }
            | Op::Fract { src, .. }
            | Op::Exp { src, .. }
            | Op::Exp2 { src, .. }
            | Op::Log { src, .. }
            | Op::Log2 { src, .. }
            | Op::Sign { src, .. }
            | Op::Trunc { src, .. }
            | Op::Ceil { src, .. }
            | Op::Round { src, .. }
            | Op::DfDx { src, .. }
            | Op::DfDy { src, .. }
            | Op::Fwidth { src, .. }
            | Op::MaskedMov { src, .. }
            | Op::BitCast { src, .. }
            | Op::IntUn { src, .. }
            | Op::BitUn { src, .. }
            | Op::TextureSize2D { lod: src, .. }
            | Op::TextureSize3D { lod: src, .. }
            | Op::LoopPush { cond: src, .. }
            | Op::MaskPush { cond: src, .. }
            | Op::LoadUniformIndexed { idx: src, .. }
            | Op::LoadRegIndexed { idx: src, .. }
            | Op::ExitIf { cond: src, .. }
            | Op::MaskedClearIf { cond: src, .. } => {
                changed |= alias_scalar(alias, src);
            }
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. }
            | Op::Mod { a, b, .. }
            | Op::FloorMod { a, b, .. }
            | Op::BitBin { a, b, .. }
            | Op::IntBin { a, b, .. }
            | Op::Lt { a, b, .. }
            | Op::Le { a, b, .. }
            | Op::Gt { a, b, .. }
            | Op::Ge { a, b, .. }
            | Op::Eq { a, b, .. }
            | Op::Ne { a, b, .. }
            | Op::And { a, b, .. }
            | Op::Or { a, b, .. }
            | Op::Min { a, b, .. }
            | Op::Max { a, b, .. }
            | Op::Pow { a, b, .. }
            | Op::Atan2 { y: a, x: b, .. }
            | Op::MaskedAdd { a, b, .. }
            | Op::MaskedSub { a, b, .. }
            | Op::MaskedMul { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::IfCmp { a, b, .. }
            | Op::ExitIfCmp { a, b, .. }
            | Op::Step { edge: a, x: b, .. }
            | Op::Sample2D { u: a, v: b, .. }
            | Op::StoreRegIndexed { idx: a, src: b, .. } => {
                changed |= alias_scalar(alias, a);
                changed |= alias_scalar(alias, b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. }
            | Op::Select {
                cond: a,
                t: b,
                f: c,
                ..
            }
            | Op::Sample2DLod {
                u: a, v: b, lod: c, ..
            }
            | Op::SampleCube {
                x: a, y: b, z: c, ..
            }
            | Op::TexelFetch2D {
                x: a, y: b, lod: c, ..
            }
            | Op::Sample2DShadow {
                u: a,
                v: b,
                ref_z: c,
                ..
            }
            | Op::Sample2DArray {
                u: a,
                v: b,
                layer: c,
                ..
            }
            | Op::Sample3D {
                u: a, v: b, w: c, ..
            }
            | Op::BitfieldExtract {
                val: a,
                offset: b,
                bits: c,
                ..
            } => {
                changed |= alias_scalar(alias, a);
                changed |= alias_scalar(alias, b);
                changed |= alias_scalar(alias, c);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                changed |= alias_scalar(alias, base);
                changed |= alias_scalar(alias, insert);
                changed |= alias_scalar(alias, offset);
                changed |= alias_scalar(alias, bits);
            }
            Op::Dot3 { dst, a, b, .. } | Op::Cross3 { dst, a, b, .. } => {
                changed |= alias_range(alias, a, 3, Some(*dst));
                changed |= alias_range(alias, b, 3, Some(*dst));
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                count,
                score,
                ..
            } => {
                if *score != u16::MAX {
                    changed |= alias_scalar(alias, score);
                }
                let write = Some(*dst);
                changed |= alias_range(alias, dir, 3, write);
                changed |= alias_range(alias, base, 3 * usize::from(*count), write);
            }
            Op::ReduceDot3 {
                dst,
                dir,
                base,
                count,
                ..
            } => {
                let write = Some(*dst);
                changed |= alias_range(alias, dir, 3, write);
                changed |= alias_range(alias, base, 3 * usize::from(*count), write);
            }
            Op::Norm3 { dst, src } => {
                changed |= alias_range(alias, src, 3, Some(*dst));
            }
            Op::Reflect3 { dst, i, n } => {
                let write = Some(*dst);
                changed |= alias_range(alias, i, 3, write);
                changed |= alias_range(alias, n, 3, write);
            }
            Op::Smoothstep {
                dst,
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = usize::from(*count);
                let write = Some(*dst);
                for (r, bit) in [(&mut *x, 0b100u8), (&mut *e0, 0b1), (&mut *e1, 0b10)] {
                    if *flags & bit != 0 {
                        changed |= alias_scalar(alias, r);
                    }
                }
                for (base, bit) in [(&mut *x, 0b100u8), (&mut *e0, 0b1), (&mut *e1, 0b10)] {
                    let len = if *flags & bit != 0 { 1 } else { n };
                    changed |= alias_range(alias, base, len, write);
                }
            }
            Op::VecMov {
                count, dst, src, ..
            }
            | Op::VecMaskedMov {
                count, dst, src, ..
            }
            | Op::VecUn {
                count, dst, src, ..
            } => {
                changed |= alias_range(alias, src, usize::from(*count), Some(*dst));
            }
            Op::VecBinS {
                count, dst, a, s, ..
            } => {
                changed |= alias_scalar(alias, s);
                changed |= alias_range(alias, a, usize::from(*count), Some(*dst));
            }
            Op::VecBin {
                count, dst, a, b, ..
            } => {
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, b, n, write);
            }
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
                ..
            }
            | Op::VecMaskedFmaddS {
                count,
                dst,
                a,
                s,
                c,
                ..
            }
            | Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
                ..
            } => {
                changed |= alias_scalar(alias, s);
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, c, n, write);
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
            } => {
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, b, n, write);
                changed |= alias_range(alias, c, n, write);
            }
            Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f: fv,
                ..
            } => {
                changed |= alias_scalar(alias, cond);
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, t, n, write);
                changed |= alias_range(alias, fv, n, write);
            }
            Op::VecMixS {
                count,
                dst,
                a,
                b,
                t,
                ..
            } => {
                changed |= alias_scalar(alias, t);
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, b, n, write);
            }
            Op::VecClampS {
                count,
                dst,
                src,
                lo,
                hi,
                ..
            } => {
                changed |= alias_scalar(alias, lo);
                changed |= alias_scalar(alias, hi);
                changed |= alias_range(alias, src, usize::from(*count), Some(*dst));
            }
            Op::VecStoreOutput { count, src, .. } => {
                changed |= alias_range(alias, src, usize::from(*count), None);
            }
            Op::ReturnVec4 { src } => {
                changed |= alias_range(alias, src, 4, None);
            }
            Op::SampleCubeLod { dir, lod, .. }
            | Op::SampleCubeShadow {
                dir, ref_z: lod, ..
            }
            | Op::Sample2DArrayLod { uvl: dir, lod, .. }
            | Op::Sample2DArrayShadow {
                uvl: dir,
                ref_z: lod,
                ..
            }
            | Op::Sample3DLod { uvw: dir, lod, .. }
            | Op::TexelFetch2DArray { xyl: dir, lod, .. }
            | Op::TexelFetch3D { xyz: dir, lod, .. } => {
                changed |= alias_scalar(alias, lod);
                changed |= alias_range(alias, dir, 3, None);
            }
            _ => {}
        }
        changed
    }
}

/// Replaces reads of `dst` with `src` for `Mov { dst, src }` within each basic block, tracking
/// aliases until either side is overwritten. Range reads follow the chain only while their lanes
/// stay contiguous and never resolve below the op's own destination range, and dead-op elimination
/// drops any copy whose `dst` becomes unread.
#[inline(never)]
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

/// Copy destinations `propagate_single_defs` may rewrite: the register's only write is an
/// unmasked `Mov`, it holds no initialised or ranged value, and its source is invariant, or
/// written once earlier by a full-lane write. A must-analysis over the real control-flow edges
/// then proves the copy reaches every read, so a path that skips it keeps its own register.
pub(super) fn single_def_copies(shader: &CompiledShader) -> RegMap<u16> {
    let n = shader.num_regs;
    let ops = &shader.ops;
    if ops.is_empty() || !ops.iter().any(|op| matches!(op, Op::Mov { .. })) {
        return RegMap::default();
    }
    let writes_ops = count_writes(ops, n);
    let mut writes_total = writes_ops.clone();
    for op in &shader.setup_ops {
        op.bump_writes_into(&mut writes_total);
    }
    let mut initialised = vec![false; n];
    let inits = shader.const_inits.iter().map(|&(r, _)| r);
    for r in inits.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        if let Some(slot) = initialised.get_mut(r as usize) {
            *slot = true;
        }
    }
    let mut ranged = vec![false; n];
    for op in shader.setup_ops.iter().chain(ops) {
        op.for_each_range(|base, len| {
            for k in 0..len {
                if let Some(slot) = ranged.get_mut(base as usize + k) {
                    *slot = true;
                }
            }
        });
    }
    let mut def_at = vec![usize::MAX; n];
    let mut op_writes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        op_writes.clear();
        op.collect_writes(&mut op_writes);
        for &r in &op_writes {
            if let Some(slot) = def_at.get_mut(r as usize) {
                if *slot == usize::MAX {
                    *slot = i;
                }
            }
        }
    }

    // One analysis bit per copy and per distinct source definition, so a read must be preceded by
    // both the copy and, for a chained source, the write that gave it the copied value.
    let mut candidate: Vec<Option<u32>> = vec![None; n];
    let mut copies: Vec<(u16, u16, u32, Option<u32>)> = Vec::new();
    let mut op_bits: Vec<(u32, u32)> = Vec::new();
    let mut def_bits = vec![u32::MAX; ops.len()];
    let mut bits = 0u32;
    for (i, op) in ops.iter().enumerate() {
        let Op::Mov { dst, src } = *op else { continue };
        if dst == src || writes_total.get(dst as usize).copied() != Some(1) {
            continue;
        }
        if initialised.get(dst as usize).copied().unwrap_or(false)
            || ranged.get(dst as usize).copied().unwrap_or(false)
            || candidate.get(dst as usize).copied().flatten().is_some()
        {
            continue;
        }
        let source_bit = match writes_ops.get(src as usize).copied() {
            Some(0) => None,
            Some(1) => {
                let def = def_at.get(src as usize).copied().unwrap_or(usize::MAX);
                if def >= i || !ops.get(def).is_some_and(Op::writes_all_lanes) {
                    continue;
                }
                if def_bits[def] == u32::MAX {
                    op_bits.push((def as u32, bits));
                    def_bits[def] = bits;
                    bits += 1;
                }
                Some(def_bits[def])
            }
            _ => continue,
        };
        op_bits.push((i as u32, bits));
        candidate[dst as usize] = Some(bits);
        copies.push((dst, src, bits, source_bit));
        bits += 1;
    }
    if copies.is_empty() {
        return RegMap::default();
    }
    op_bits.sort_unstable_by_key(|&(op, _)| op);

    let ins = must_reach(ops, &op_bits, bits);

    let mut dominated = vec![true; bits as usize];
    let mut source_of: Vec<Option<u32>> = vec![None; bits as usize];
    for &(_, _, bit, source_bit) in &copies {
        source_of[bit as usize] = source_bit;
    }
    let mut reads = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let Some(bit) = candidate.get(r as usize).copied().flatten() else {
                continue;
            };
            let proven = ins.bit_set(i, bit)
                && source_of[bit as usize].is_none_or(|source| ins.bit_set(i, source));
            if !proven {
                dominated[bit as usize] = false;
            }
        }
    }
    let mut replace = RegMap::new(n);
    for &(dst, src, bit, _) in &copies {
        if dominated[bit as usize] {
            replace.insert(dst, src);
        }
    }
    replace
}

/// Rewrites every read of a provably single-definition copy's destination to its source, so a
/// `Mov` that survives per-block propagation across a merge point disappears.
#[inline(never)]
pub(super) fn propagate_single_defs(shader: &mut CompiledShader) -> bool {
    let mut replace = single_def_copies(shader);
    if replace.is_empty() {
        return false;
    }
    for key in 0..replace.slots.len() {
        let Some(mut to) = replace.get(key as u16) else {
            continue;
        };
        for _ in 0..64 {
            match replace.get(to) {
                Some(next) if next != to => to = next,
                _ => break,
            }
        }
        replace.insert(key as u16, to);
    }
    let mut map = ScalarReadState::new(ScalarReadMap::Regs(&replace));
    for op in &mut shader.ops {
        op.for_each_scalar_read_mut(&mut map);
    }
    map.changed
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
