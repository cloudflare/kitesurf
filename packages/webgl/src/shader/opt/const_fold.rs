// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Draw-constant folding and constant-branch elimination.

use super::*;

/// Evaluates one raw 32-bit `IntBinOp`, matching the VM's lane semantics.
pub(super) fn eval_int_bin(op: IntBinOp, x: u32, y: u32) -> u32 {
    let (sx, sy) = (x as i32, y as i32);
    match op {
        IntBinOp::Add => sx.wrapping_add(sy) as u32,
        IntBinOp::Sub => sx.wrapping_sub(sy) as u32,
        IntBinOp::Mul => sx.wrapping_mul(sy) as u32,
        IntBinOp::DivS => {
            if sy == 0 {
                0
            } else {
                sx.wrapping_div(sy) as u32
            }
        }
        IntBinOp::DivU => x.checked_div(y).unwrap_or(0),
        IntBinOp::RemS => {
            if sy == 0 {
                0
            } else {
                sx.wrapping_rem(sy) as u32
            }
        }
        IntBinOp::RemU => x.checked_rem(y).unwrap_or(0),
        IntBinOp::MinS => sx.min(sy) as u32,
        IntBinOp::MaxS => sx.max(sy) as u32,
        IntBinOp::MinU => x.min(y),
        IntBinOp::MaxU => x.max(y),
        IntBinOp::Eq => bool_mask(x == y),
        IntBinOp::Ne => bool_mask(x != y),
        IntBinOp::LtS => bool_mask(sx < sy),
        IntBinOp::LeS => bool_mask(sx <= sy),
        IntBinOp::GtS => bool_mask(sx > sy),
        IntBinOp::GeS => bool_mask(sx >= sy),
        IntBinOp::LtU => bool_mask(x < y),
        IntBinOp::LeU => bool_mask(x <= y),
        IntBinOp::GtU => bool_mask(x > y),
        IntBinOp::GeU => bool_mask(x >= y),
    }
}

/// Evaluates one raw 32-bit `IntUnOp`, matching the VM's lane semantics.
pub(super) fn eval_int_un(op: IntUnOp, x: u32) -> u32 {
    let sx = x as i32;
    match op {
        IntUnOp::Neg => sx.wrapping_neg() as u32,
        IntUnOp::AbsS => sx.wrapping_abs() as u32,
        IntUnOp::SignS => {
            if sx > 0 {
                1
            } else if sx < 0 {
                u32::MAX
            } else {
                0
            }
        }
        IntUnOp::BitNot => !x,
        IntUnOp::IntToFloat => (sx as f32).to_bits(),
        IntUnOp::UintToFloat => (x as f32).to_bits(),
        IntUnOp::FloatToInt => (f32::from_bits(x) as i32) as u32,
        IntUnOp::FloatToUint => f32::from_bits(x) as u32,
        IntUnOp::IntToBool => bool_mask(x != 0),
        IntUnOp::BoolToInt => u32::from(x != 0),
    }
}

fn bool_mask(value: bool) -> u32 {
    if value {
        u32::MAX
    } else {
        0
    }
}

/// Draw-constant tracking for the algebraic fold. Only registers that `ops` never write, plus
/// the fresh registers folded values are stored in, are treated as constants, so loop induction
/// variables and conditionally reassigned registers are never folded.
#[derive(Default)]
pub(super) struct ConstFold {
    /// Bit pattern of each register known to hold a constant at the current program point.
    pub(super) known: RegMap<u32>,
    /// Bit pattern of registers constant for the whole draw, safe across control flow.
    pub(super) immutable: RegMap<u32>,
    /// Constant register per `f32` bit pattern, so folded values reuse `const_inits` entries.
    pub(super) by_bits: Box<FxHashMap<u32, u16>>,
    /// `const_inits` entries created for folded values, appended after the pass.
    pub(super) created: Vec<(u16, f32)>,
    /// Next free register for a folded constant.
    pub(super) next: u16,
    /// Registers holding the negation of another register in the current block.
    pub(super) neg_of: Vec<RelSlot>,
    /// Registers holding an `Abs` result in the current block.
    pub(super) abs_set: Vec<u32>,
    /// Registers holding an integral result of a rounding op in the current block.
    pub(super) integral_set: Vec<u32>,
    /// Registers holding the `Sqrt` of another register in the current block.
    pub(super) sqrt_of: Vec<RelSlot>,
    /// Registers holding `Min`/`Max` of two registers in the current block.
    pub(super) min_of: Vec<RelSlot>,
    pub(super) max_of: Vec<RelSlot>,
    /// Write version per register, bumped by every write.
    pub(super) ver: Vec<u32>,
    /// Current block epoch; zero marks an invalidated relation slot.
    pub(super) epoch: u32,
    /// Reused per-op write list.
    pub(super) scratch: Vec<u16>,
}

impl ConstFold {
    #[inline(never)]
    pub(super) fn prepare(&mut self, const_inits: &[(u16, f32)], writes: &[u32], num_regs: usize) {
        let mut table_len = num_regs;
        let mut immutable_len = num_regs;
        let mut immutable_count = 0usize;
        for &(r, _) in const_inits {
            let len = r as usize + 1;
            table_len = table_len.max(len);
            if writes.get(r as usize).copied().unwrap_or(0) == 0 {
                immutable_len = immutable_len.max(len);
                immutable_count += 1;
            }
        }
        self.immutable.reset(immutable_len);
        self.known.reset(immutable_len);
        self.by_bits.clear();
        self.by_bits.reserve(immutable_count);
        for &(r, v) in const_inits {
            if writes.get(r as usize).copied().unwrap_or(0) == 0 {
                let bits = v.to_bits();
                self.immutable.set_in_range(r, bits);
                self.known.set_in_range(r, bits);
                self.by_bits.entry(bits).or_insert(r);
            }
        }
        self.next = num_regs.min(u16::MAX as usize) as u16;
        self.created.clear();
        reset_rel_slots(&mut self.neg_of, table_len);
        self.abs_set.clear();
        self.abs_set.resize(table_len, 0);
        self.integral_set.clear();
        self.integral_set.resize(table_len, 0);
        reset_rel_slots(&mut self.sqrt_of, table_len);
        reset_rel_slots(&mut self.min_of, table_len);
        reset_rel_slots(&mut self.max_of, table_len);
        self.ver.clear();
        self.ver.resize(table_len, 0);
        self.epoch = 1;
        self.scratch.clear();
    }

    pub(super) fn ensure(&mut self, r: u16) {
        let len = r as usize + 1;
        if len > self.ver.len() {
            self.ver.resize(len, 0);
            extend_rel_slots(&mut self.neg_of, len);
            self.abs_set.resize(len, 0);
            self.integral_set.resize(len, 0);
            extend_rel_slots(&mut self.sqrt_of, len);
            extend_rel_slots(&mut self.min_of, len);
            extend_rel_slots(&mut self.max_of, len);
        }
    }

    pub(super) fn version(&self, r: u16) -> u32 {
        self.ver.get(r as usize).copied().unwrap_or(0)
    }

    pub(super) fn bump_epoch(&mut self) {
        if self.epoch == u32::MAX {
            self.neg_of.fill(RelSlot::EMPTY);
            self.abs_set.fill(0);
            self.integral_set.fill(0);
            self.sqrt_of.fill(RelSlot::EMPTY);
            self.min_of.fill(RelSlot::EMPTY);
            self.max_of.fill(RelSlot::EMPTY);
            self.epoch = 1;
        } else {
            self.epoch += 1;
        }
    }

    #[inline(never)]
    pub(super) fn reset(&mut self) {
        self.known.copy_from(&self.immutable);
        self.bump_epoch();
    }

    pub(super) fn rel_unary(&self, table: &[RelSlot], key: u16) -> Option<u16> {
        let slot = table.get(key as usize)?;
        if slot.epoch != self.epoch {
            return None;
        }
        let src = slot.value.0;
        (self.version(src) == slot.ver_a).then_some(src)
    }

    pub(super) fn rel_minmax(&self, table: &[RelSlot], inner: u16, outer: u16) -> Option<u16> {
        let slot = table.get(inner as usize)?;
        if slot.epoch != self.epoch {
            return None;
        }
        let (x, y) = slot.value;
        if outer != x && outer != y {
            return None;
        }
        if self.version(x) != slot.ver_a || self.version(y) != slot.ver_b {
            return None;
        }
        Some(inner)
    }

    pub(super) fn value(&self, r: u16) -> Option<f32> {
        self.known.get(r).map(f32::from_bits)
    }

    pub(super) fn finite(&self, r: u16) -> Option<f32> {
        self.value(r).filter(|v| v.is_finite())
    }

    pub(super) fn is_zero(&self, r: u16) -> bool {
        self.value(r) == Some(0.0)
    }

    pub(super) fn is_one(&self, r: u16) -> bool {
        self.value(r) == Some(1.0)
    }

    pub(super) fn is_minus_one(&self, r: u16) -> bool {
        self.value(r) == Some(-1.0)
    }

    /// The register holding `value`, reusing a `const_inits` entry with the same bit pattern or
    /// allocating a fresh one.
    pub(super) fn constant(&mut self, value: f32) -> Option<u16> {
        let bits = value.to_bits();
        if let Some(&r) = self.by_bits.get(&bits) {
            return Some(r);
        }
        if self.next == u16::MAX {
            return None;
        }
        let r = self.next;
        self.next += 1;
        self.ensure(r);
        self.by_bits.insert(bits, r);
        self.immutable.insert(r, bits);
        self.known.insert(r, bits);
        self.created.push((r, value));
        Some(r)
    }

    /// Folds `dst = value` into a `Mov` of a constant register, unless the result is not finite.
    pub(super) fn fold(&mut self, dst: u16, value: f32) -> Option<Op> {
        if !value.is_finite() {
            return None;
        }
        self.constant(value).map(|src| Op::Mov { dst, src })
    }

    pub(super) fn zero_mov(&mut self, dst: u16) -> Option<Op> {
        self.constant(0.0).map(|src| Op::Mov { dst, src })
    }

    pub(super) fn unary(&mut self, dst: u16, src: u16, f: impl Fn(f32) -> f32) -> Option<Op> {
        let x = self.finite(src)?;
        self.fold(dst, f(x))
    }

    /// Folds a rounding op whose source already holds an integral result; rounding is the
    /// identity on integral floats, including `-0.0`, infinities, and NaNs.
    pub(super) fn rounding(&mut self, dst: u16, src: u16, f: impl Fn(f32) -> f32) -> Option<Op> {
        if self.integral_set.get(src as usize).copied() == Some(self.epoch) {
            return Some(Op::Mov { dst, src });
        }
        self.unary(dst, src, f)
    }

    pub(super) fn binary(
        &mut self,
        dst: u16,
        a: u16,
        b: u16,
        f: impl Fn(f32, f32) -> f32,
    ) -> Option<Op> {
        let x = self.finite(a)?;
        let y = self.finite(b)?;
        self.fold(dst, f(x, y))
    }

    pub(super) fn add(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            return self.fold(dst, x + y);
        }
        if self.is_zero(b) {
            return Some(Op::Mov { dst, src: a });
        }
        if self.is_zero(a) {
            return Some(Op::Mov { dst, src: b });
        }
        None
    }

    pub(super) fn sub(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            return self.fold(dst, x - y);
        }
        if self.is_zero(b) {
            return Some(Op::Mov { dst, src: a });
        }
        None
    }

    pub(super) fn mul(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            return self.fold(dst, x * y);
        }
        if self.is_zero(a) || self.is_zero(b) {
            return self.zero_mov(dst);
        }
        if self.is_one(b) {
            return Some(Op::Mov { dst, src: a });
        }
        if self.is_one(a) {
            return Some(Op::Mov { dst, src: b });
        }
        if self.is_minus_one(b) {
            return Some(Op::Neg { dst, src: a });
        }
        if self.is_minus_one(a) {
            return Some(Op::Neg { dst, src: b });
        }
        None
    }

    /// Folds `a * b + c` on draw constants and applies the fast-math identities a compiler may
    /// assume: a zero factor drops the product, a zero addend drops the add, and a one factor
    /// drops the multiply.
    pub(super) fn mul_add(&mut self, dst: u16, a: u16, b: u16, c: u16) -> Option<Op> {
        if let (Some(x), Some(y), Some(z)) = (self.finite(a), self.finite(b), self.finite(c)) {
            return self.fold(dst, x * y + z);
        }
        if self.is_zero(a) || self.is_zero(b) {
            return Some(Op::Mov { dst, src: c });
        }
        if self.is_zero(c) {
            return Some(Op::Mul { dst, a, b });
        }
        if self.is_one(a) {
            return Some(Op::Add { dst, a: b, b: c });
        }
        if self.is_one(b) {
            return Some(Op::Add { dst, a, b: c });
        }
        None
    }

    pub(super) fn div(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            if y != 0.0 {
                return self.fold(dst, x / y);
            }
        }
        if self.is_one(b) {
            return Some(Op::Mov { dst, src: a });
        }
        None
    }

    /// Folds `select(cond, t, f)`: identical arms collapse to a copy, and a draw-constant
    /// condition picks the arm its mask bits select.
    pub(super) fn select(&mut self, dst: u16, cond: u16, t: u16, f: u16) -> Option<Op> {
        if t == f {
            return Some(Op::Mov { dst, src: t });
        }
        let bits = self.value(cond)?.to_bits();
        match bits {
            0 => Some(Op::Mov { dst, src: f }),
            u32::MAX => Some(Op::Mov { dst, src: t }),
            _ => None,
        }
    }

    /// Folds `dst = bits` into a `Mov` of a constant register, preserving mask and NaN patterns.
    pub(super) fn fold_bits(&mut self, dst: u16, bits: u32) -> Option<Op> {
        self.constant(f32::from_bits(bits))
            .map(|src| Op::Mov { dst, src })
    }

    pub(super) fn compare(&mut self, dst: u16, a: u16, b: u16, op: CmpOp) -> Option<Op> {
        let (x, y) = (self.value(a)?, self.value(b)?);
        self.fold_bits(dst, cmp_bits(op, x, y))
    }

    /// Folds `step(edge, x)` to the `0.0`/`1.0` bits `x >= edge` selects, NaN included.
    pub(super) fn step(&mut self, dst: u16, edge: u16, x: u16) -> Option<Op> {
        let (e, v) = (self.value(edge)?, self.value(x)?);
        let one = if v >= e { 1.0f32 } else { 0.0 };
        self.fold_bits(dst, one.to_bits())
    }

    pub(super) fn bitwise(
        &mut self,
        dst: u16,
        a: u16,
        b: u16,
        f: impl Fn(u32, u32) -> u32,
    ) -> Option<Op> {
        let (x, y) = (self.value(a)?.to_bits(), self.value(b)?.to_bits());
        self.fold_bits(dst, f(x, y))
    }

    pub(super) fn bit_not(&mut self, dst: u16, src: u16) -> Option<Op> {
        self.fold_bits(dst, !self.value(src)?.to_bits())
    }

    pub(super) fn int_bin(&mut self, dst: u16, op: IntBinOp, a: u16, b: u16) -> Option<Op> {
        let (x, y) = (self.known.get(a)?, self.known.get(b)?);
        self.fold_bits(dst, eval_int_bin(op, x, y))
    }

    pub(super) fn int_un(&mut self, dst: u16, op: IntUnOp, src: u16) -> Option<Op> {
        let x = self.known.get(src)?;
        self.fold_bits(dst, eval_int_un(op, x))
    }

    /// The three finite constants held at `base..base + 3`.
    pub(super) fn vector3(&self, base: u16) -> Option<[f32; 3]> {
        Some([
            self.finite(base)?,
            self.finite(base.wrapping_add(1))?,
            self.finite(base.wrapping_add(2))?,
        ])
    }

    /// Folds `dot(a, b)` when one side is a constant with at most one non-zero lane, matching the
    /// VM's `a0*b0 + a1*b1 + a2*b2` evaluation order.
    pub(super) fn dot3(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        let ca = self.vector3(a);
        let cb = self.vector3(b);
        if let (Some(va), Some(vb)) = (ca, cb) {
            return self.fold(dst, (va[0] * vb[0] + va[1] * vb[1]) + va[2] * vb[2]);
        }
        let (constant, other, constant_base) = match (ca, cb) {
            (Some(c), None) => (c, b, a),
            (None, Some(c)) => (c, a, b),
            _ => return None,
        };
        let mut nonzero = None;
        for (k, &value) in constant.iter().enumerate() {
            if value.to_bits() == 0 {
                continue;
            }
            if nonzero.is_some() {
                return None;
            }
            nonzero = Some(k);
        }
        let Some(k) = nonzero else {
            return self.zero_mov(dst);
        };
        let src = other.wrapping_add(k as u16);
        if constant[k] == 1.0 {
            return Some(Op::Mov { dst, src });
        }
        if constant[k] == -1.0 {
            return Some(Op::Neg { dst, src });
        }
        Some(Op::Mul {
            dst,
            a: src,
            b: constant_base.wrapping_add(k as u16),
        })
    }

    /// The replacement for `op` when it folds to a constant or matches a fast-math identity.
    #[inline(never)]
    pub(super) fn rewrite(&mut self, op: Op) -> Option<Op> {
        match op {
            Op::Add { dst, a, b } => self.add(dst, a, b),
            Op::Sub { dst, a, b } => self.sub(dst, a, b),
            Op::Mul { dst, a, b } => self.mul(dst, a, b),
            Op::MulAdd { dst, a, b, c } => self.mul_add(dst, a, b, c),
            Op::Div { dst, a, b } => {
                if self.is_one(a) {
                    if let Some(src) = self.rel_unary(&self.sqrt_of, b) {
                        return Some(Op::Rsqrt { dst, src });
                    }
                }
                self.div(dst, a, b)
            }
            Op::Dot3 { dst, a, b } => self.dot3(dst, a, b),
            Op::Select { dst, cond, t, f } => self.select(dst, cond, t, f),
            Op::Lt { dst, a, b } => self.compare(dst, a, b, CmpOp::Lt),
            Op::Le { dst, a, b } => self.compare(dst, a, b, CmpOp::Le),
            Op::Gt { dst, a, b } => self.compare(dst, a, b, CmpOp::Gt),
            Op::Ge { dst, a, b } => self.compare(dst, a, b, CmpOp::Ge),
            Op::Eq { dst, a, b } => self.compare(dst, a, b, CmpOp::Eq),
            Op::Ne { dst, a, b } => self.compare(dst, a, b, CmpOp::Ne),
            Op::Step { dst, edge, x } => self.step(dst, edge, x),
            Op::IntBin { dst, op, a, b } => self.int_bin(dst, op, a, b),
            Op::IntUn { dst, op, src } => self.int_un(dst, op, src),
            Op::And { dst, a, b } => self.bitwise(dst, a, b, |x, y| x & y),
            Op::Or { dst, a, b } => self.bitwise(dst, a, b, |x, y| x | y),
            Op::Not { dst, src } => self.bit_not(dst, src),
            Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f,
            } => {
                let src = match self.value(cond)?.to_bits() {
                    0 => f,
                    u32::MAX => t,
                    _ => return None,
                };
                Some(Op::VecMov { count, dst, src })
            }
            Op::Neg { dst, src } => {
                if let Some(inner) = self.rel_unary(&self.neg_of, src) {
                    return Some(Op::Mov { dst, src: inner });
                }
                self.unary(dst, src, |x| -x)
            }
            Op::Abs { dst, src } => {
                if self.abs_set.get(src as usize).copied() == Some(self.epoch) {
                    return Some(Op::Mov { dst, src });
                }
                self.unary(dst, src, f32::abs)
            }
            Op::Floor { dst, src } => self.rounding(dst, src, f32::floor),
            Op::Fract { dst, src } => self.unary(dst, src, |x: f32| x - x.floor()),
            Op::Ceil { dst, src } => self.rounding(dst, src, f32::ceil),
            Op::Trunc { dst, src } => self.rounding(dst, src, f32::trunc),
            Op::Sign { dst, src } => self.unary(dst, src, |x: f32| {
                if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }),
            Op::Sqrt { dst, src } => {
                let x = self.finite(src)?;
                if x < 0.0 {
                    return None;
                }
                self.fold(dst, x.sqrt())
            }
            // Match the VM's `Lane4::min`/`max` exactly (`a < b` / `a > b`), not `f32::min`.
            Op::Min { dst, a, b } if a == b => Some(Op::Mov { dst, src: a }),
            Op::Max { dst, a, b } if a == b => Some(Op::Mov { dst, src: a }),
            Op::Min { dst, a, b } => {
                for (outer, inner) in [(a, b), (b, a)] {
                    if self.rel_minmax(&self.min_of, inner, outer).is_some() {
                        return Some(Op::Mov { dst, src: inner });
                    }
                }
                self.binary(dst, a, b, |x, y| if x < y { x } else { y })
            }
            Op::Max { dst, a, b } => {
                for (outer, inner) in [(a, b), (b, a)] {
                    if self.rel_minmax(&self.max_of, inner, outer).is_some() {
                        return Some(Op::Mov { dst, src: inner });
                    }
                }
                self.binary(dst, a, b, |x, y| if x > y { x } else { y })
            }
            _ => None,
        }
    }

    pub(super) fn write_tracked(&mut self, r: u16, mov: Option<(u16, u16)>) {
        self.ensure(r);
        let i = r as usize;
        self.neg_of[i].epoch = 0;
        self.sqrt_of[i].epoch = 0;
        self.min_of[i].epoch = 0;
        self.max_of[i].epoch = 0;
        self.abs_set[i] = 0;
        self.integral_set[i] = 0;
        self.ver[i] += 1;
        let value = match mov {
            Some((dst, src)) if dst == r => self.known.get(src),
            _ => None,
        };
        match value {
            Some(bits) => self.known.insert(r, bits),
            None => self.known.remove(r),
        }
    }

    /// Updates the tracked constants from the op that was actually emitted at this point.
    #[inline(never)]
    pub(super) fn track(&mut self, op: Op) {
        let mov = match op {
            Op::Mov { dst, src } => Some((dst, src)),
            _ => None,
        };
        let mut writes = std::mem::take(&mut self.scratch);
        writes.clear();
        op.collect_writes(&mut writes);
        let any = !writes.is_empty();
        for &r in &writes {
            self.write_tracked(r, mov);
        }
        self.scratch = writes;
        if !any {
            return;
        }
        match op {
            Op::Neg { dst, src } if dst != src => {
                let ver_a = self.version(src);
                self.ensure(dst);
                self.neg_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (src, 0),
                    ver_a,
                    ver_b: 0,
                };
            }
            Op::Abs { dst, .. } => {
                self.ensure(dst);
                self.abs_set[dst as usize] = self.epoch;
            }
            Op::BitBin {
                op: BitOp::And,
                dst,
                a,
                b,
            } => {
                let mask = self.value(b).or_else(|| self.value(a)).map(|v| {
                    if v.is_finite() {
                        (v as i64) as i32
                    } else {
                        0
                    }
                });
                if mask.is_some_and(|m| (m as u32) & 0x8000_0000 == 0) {
                    self.ensure(dst);
                    self.abs_set[dst as usize] = self.epoch;
                }
            }
            Op::Floor { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Round { dst, .. } => {
                self.ensure(dst);
                self.integral_set[dst as usize] = self.epoch;
            }
            Op::Mov { dst, src }
                if self.integral_set.get(src as usize).copied() == Some(self.epoch) =>
            {
                self.ensure(dst);
                self.integral_set[dst as usize] = self.epoch;
            }
            Op::Sqrt { dst, src } if dst != src => {
                let ver_a = self.version(src);
                self.ensure(dst);
                self.sqrt_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (src, 0),
                    ver_a,
                    ver_b: 0,
                };
            }
            Op::Min { dst, a, b } if dst != a && dst != b => {
                let ver_a = self.version(a);
                let ver_b = self.version(b);
                self.ensure(dst);
                self.min_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (a, b),
                    ver_a,
                    ver_b,
                };
            }
            Op::Max { dst, a, b } if dst != a && dst != b => {
                let ver_a = self.version(a);
                let ver_b = self.version(b);
                self.ensure(dst);
                self.max_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (a, b),
                    ver_a,
                    ver_b,
                };
            }
            _ => {}
        }
    }
}

/// Folds arithmetic on draw-constant registers and applies the algebraic identities a fast-math
/// shader compiler may assume. Runs first so copy propagation and dead-op elimination clean up.
#[inline(never)]
pub(super) fn fold_constants(shader: &mut CompiledShader, scratch: &mut Scratch) {
    let n = shader.num_regs;
    let Scratch {
        ver,
        targets,
        const_fold,
        ..
    } = scratch;
    fill_write_counts(&shader.ops, n, ver);
    fill_jump_targets(&shader.ops, targets);
    const_fold.prepare(&shader.const_inits, ver.as_slice(), n);
    for (i, op) in shader.ops.iter_mut().enumerate() {
        if targets[i] {
            const_fold.reset();
        }
        if let Some(rewritten) = const_fold.rewrite(*op) {
            *op = rewritten;
        }
        const_fold.track(*op);
        if op.is_control() {
            const_fold.reset();
        }
    }
    shader.num_regs = shader.num_regs.max(const_fold.next as usize);
    shader.const_inits.append(&mut const_fold.created);
}

/// For every op index, whether a lane-retiring op can have run at or before it on some path, so
/// the mask a folded branch sat under may already have cleared lanes. `discard` and a divergent
/// `return` clear `alive`, which is what makes a masked write differ from an unmasked one; a back
/// edge that re-enters a point after a later kill counts too. One pass over the stream.
pub(super) fn lane_kill_reach_all(ops: &[Op]) -> Vec<bool> {
    let kill = |op: &Op| matches!(op, Op::Discard | Op::ReturnVec4 { .. });
    // `spans` is a difference array over the loop bodies a kill-carrying back edge covers.
    let mut spans = vec![0i32; ops.len() + 1];
    let mut kills = vec![0u32; ops.len() + 1];
    for (j, op) in ops.iter().enumerate() {
        kills[j + 1] = kills[j] + u32::from(kill(op));
        if let Some(t) = op.jump_target() {
            let t = t as usize;
            if t <= j && kills[j + 1] - kills.get(t).copied().unwrap_or(0) > 0 {
                spans[t] += 1;
                spans[j + 1] -= 1;
            }
        }
    }
    let mut out = Vec::with_capacity(ops.len());
    let mut depth = 0i32;
    for i in 0..ops.len() {
        depth += spans[i];
        out.push(depth > 0 || kills[i] > 0);
    }
    out
}

/// One constant branch a sweep may drop: the push at `at`, the `MaskPop` closing it at `pop_at`,
/// an optional `MaskElse` at `skip`, and which arm the constant condition selects.
#[derive(Clone, Copy)]
pub(super) struct ConstantBranch {
    pub(super) at: usize,
    pub(super) skip: usize,
    pub(super) pop_at: usize,
    pub(super) taken: bool,
}

/// Parses the branch starting at the `MaskPush`/`IfCmp` at `at`, if it is a well-formed one that
/// the pass can drop. `skip` names the `MaskPop` that closes the block (see `Builder::end_if`).
pub(super) fn constant_branch_at(ops: &[Op], at: usize, taken: bool) -> Option<ConstantBranch> {
    let skip = match ops.get(at) {
        Some(Op::MaskPush { skip, .. }) | Some(Op::IfCmp { skip, .. }) => *skip as usize,
        _ => return None,
    };
    if skip <= at || skip >= ops.len() {
        return None;
    }
    let pop_at = match ops[skip] {
        Op::MaskPop => skip,
        Op::MaskElse { skip: pop } => {
            let pop_at = pop as usize;
            if pop_at <= skip || pop_at >= ops.len() || !matches!(ops[pop_at], Op::MaskPop) {
                return None;
            }
            pop_at
        }
        _ => return None,
    };
    Some(ConstantBranch {
        at,
        skip,
        pop_at,
        taken,
    })
}

/// The arm a folded branch keeps: the push it replaced and the op range that survives it.
pub(super) struct KeptArm {
    pub(super) at: usize,
    pub(super) lo: usize,
    pub(super) hi: usize,
}

/// Marks every op the branches remove, and collects the kept arm of each applied one. A branch
/// inside an arm this sweep already keeps is deferred, so its own `MaskedMov` lowering sees the
/// compacted mask depth next sweep, exactly as folding one branch at a time did.
pub(super) fn mark_constant_branches(
    ops: &[Op],
    branches: &[ConstantBranch],
) -> (Vec<bool>, Vec<KeptArm>) {
    let mut deleted = vec![false; ops.len()];
    let mut kept = Vec::with_capacity(branches.len());
    let mut covered = vec![false; ops.len()];
    for b in branches {
        // A branch nested inside one this sweep already drops goes with its parent.
        if deleted[b.at] || covered[b.at] {
            continue;
        }
        deleted[b.at] = true;
        let (lo, hi) = if b.taken {
            if matches!(ops[b.skip], Op::MaskElse { .. }) {
                deleted[b.skip..=b.pop_at].fill(true);
            } else {
                deleted[b.pop_at] = true;
            }
            (b.at + 1, b.skip)
        } else if matches!(ops[b.skip], Op::MaskElse { .. }) {
            deleted[b.at..b.skip].fill(true);
            deleted[b.skip] = true;
            deleted[b.pop_at] = true;
            (b.skip + 1, b.pop_at)
        } else {
            deleted[b.at..b.skip].fill(true);
            deleted[b.pop_at] = true;
            (0, 0)
        };
        covered[lo..hi].fill(true);
        kept.push(KeptArm { at: b.at, lo, hi });
    }
    (deleted, kept)
}

/// True when no surviving op jumps into a removed one, which would land on a different branch.
pub(super) fn no_jump_into_deleted(ops: &[Op], deleted: &[bool]) -> bool {
    for (p, op) in ops.iter().enumerate() {
        if deleted[p] {
            continue;
        }
        if let Some(t) = op.jump_target() {
            if deleted.get(t as usize).copied().unwrap_or(false) {
                return false;
            }
        }
    }
    true
}

/// Applies one sweep's worth of constant branches, compacting the stream once. Falls back to the
/// first branch alone when the batch has an external jump into a removed region.
#[inline(never)]
pub(super) fn apply_constant_branches(
    shader: &mut CompiledShader,
    branches: &[ConstantBranch],
) -> bool {
    let mut attempts = [branches.len(), 1.min(branches.len())];
    for limit in std::mem::take(&mut attempts) {
        if limit == 0 {
            continue;
        }
        let (deleted, kept) = mark_constant_branches(&shader.ops, &branches[..limit]);
        if !deleted.iter().any(|&d| d) || !no_jump_into_deleted(&shader.ops, &deleted) {
            continue;
        }
        // At mask depth 0 the folded push never masked a lane, so an unmasked write matches it
        // unless a lane was already retired. The VM's masks are quad-granular (`write_batch`),
        // so an inactive quad never feeds an active one.
        let depths = mask_depths(&shader.ops);
        let reach = lane_kill_reach_all(&shader.ops);
        for arm in &kept {
            let at = arm.at;
            if depths.get(at).copied().unwrap_or(1) != 0 || reach.get(at).copied().unwrap_or(true) {
                continue;
            }
            for slot in arm.lo..arm.hi {
                // Only ops directly inside the removed mask push (depth 1, no prior kill) become
                // unmasked; nested branches or loops keep their own mask depth.
                if depths.get(slot).copied().unwrap_or(0) != 1
                    || reach.get(slot).copied().unwrap_or(true)
                {
                    continue;
                }
                let lowered = match shader.ops[slot] {
                    Op::MaskedMov { dst, src } => Some(Op::Mov { dst, src }),
                    Op::VecMaskedMov { count, dst, src } => Some(Op::VecMov { count, dst, src }),
                    _ => None,
                };
                if let Some(op) = lowered {
                    shader.ops[slot] = op;
                }
            }
        }
        let keep: Vec<bool> = deleted.iter().map(|&d| !d).collect();
        shader.ops = retain_ops(std::mem::take(&mut shader.ops), &keep);
        return true;
    }
    false
}

/// Drops `MaskPush`/`IfCmp` branches whose condition is a draw constant, so both arms become
/// straight-line ops that CSE and dead-op elimination can merge. Runs after `fold_constants`.
/// One sweep collects every foldable branch and compacts the stream once, so `F` folds cost
/// `O(ops + F)` rather than a full rescan and a fresh op vector per branch.
#[inline(never)]
pub(super) fn fold_constant_branches(shader: &mut CompiledShader, scratch: &mut Scratch) {
    // Only a `MaskPush`/`IfCmp` condition can be constant, so a branch-free shader is a no-op.
    if !has_if_head(&shader.ops) {
        return;
    }
    for _ in 0..MAX_BRANCH_FOLD_SWEEPS {
        if !fold_constant_branch_sweep(shader, scratch) {
            return;
        }
    }
}

/// Value of `r` under block-local `overrides`, falling back to the immutable draw constants.
pub(super) fn known_override(
    immutable: &RegMap<u32>,
    overrides: &RegMap<Option<u32>>,
    r: u16,
) -> Option<u32> {
    match overrides.get(r) {
        Some(value) => value,
        None => immutable.get(r),
    }
}

/// Sets a block-local override, recording the register so the next block boundary resets the
/// handful of entries this sweep actually wrote rather than every slot of the table.
#[inline]
pub(super) fn set_override(
    overrides: &mut RegMap<Option<u32>>,
    touched: &mut Vec<u16>,
    r: u16,
    value: Option<u32>,
) {
    if !overrides.contains(r) {
        touched.push(r);
    }
    overrides.insert(r, value);
}

/// Drops `r`'s override, so lookups fall back to the immutable draw constants.
#[inline]
pub(super) fn drop_override(overrides: &mut RegMap<Option<u32>>, r: u16) {
    overrides.remove(r);
}

/// Ends the current basic block, dropping every override recorded since the last boundary.
#[inline]
pub(super) fn clear_overrides(overrides: &mut RegMap<Option<u32>>, touched: &mut Vec<u16>) {
    for &r in touched.iter() {
        overrides.remove(r);
    }
    touched.clear();
}

/// One sweep: finds every branch whose condition is a draw constant and applies them together.
#[inline(never)]
pub(super) fn fold_constant_branch_sweep(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
) -> bool {
    let n = shader.num_regs;
    let Scratch {
        written,
        immutable,
        overrides,
        touched,
        targets,
        branches,
        writes_buf: writes,
        ..
    } = scratch;
    written.clear();
    written.resize(n, false);
    for op in &shader.ops {
        mark_writes(op, written, true);
    }
    fill_dense_reg_values(shader, written, immutable);
    immutable.retain(|r, _| !written.get(r as usize).copied().unwrap_or(true));
    if immutable.is_empty() {
        return false;
    }
    fill_jump_targets(&shader.ops, targets);
    overrides.reset(n);
    touched.clear();
    branches.clear();
    writes.clear();
    let mut at = 0usize;
    while at < shader.ops.len() {
        if targets[at] {
            clear_overrides(overrides, touched);
        }
        let op = shader.ops[at];
        let taken = match op {
            Op::MaskPush { cond, .. } => match known_override(immutable, overrides, cond) {
                Some(0) => Some(false),
                Some(u32::MAX) => Some(true),
                _ => None,
            },
            Op::IfCmp { op, a, b, .. } => match (
                known_override(immutable, overrides, a),
                known_override(immutable, overrides, b),
            ) {
                (Some(x), Some(y)) => match cmp_bits(op, f32::from_bits(x), f32::from_bits(y)) {
                    0 => Some(false),
                    u32::MAX => Some(true),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        if let Some(taken) = taken {
            if let Some(branch) = constant_branch_at(&shader.ops, at, taken) {
                branches.push(branch);
            }
        }
        match op {
            Op::Mov { dst, src } => match known_override(immutable, overrides, src) {
                Some(bits) => {
                    set_override(overrides, touched, dst, Some(bits));
                }
                None => {
                    if immutable.contains(dst) {
                        set_override(overrides, touched, dst, None);
                    } else {
                        drop_override(overrides, dst);
                    }
                }
            },
            _ => {
                writes.clear();
                op.collect_writes(writes);
                for &r in writes.iter() {
                    if immutable.contains(r) {
                        set_override(overrides, touched, r, None);
                    } else {
                        drop_override(overrides, r);
                    }
                }
            }
        }
        if op.is_control() {
            clear_overrides(overrides, touched);
        }
        at += 1;
    }
    if branches.is_empty() {
        return false;
    }
    apply_constant_branches(shader, branches)
}
