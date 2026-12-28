// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Basic-block common-subexpression elimination keyed by pure op identity.

use super::*;

/// The pure ops `CseKey` distinguishes.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CseOp {
    Neg,
    Not,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Sqrt,
    Rsqrt,
    Abs,
    Floor,
    Fract,
    Exp,
    Exp2,
    Log,
    Log2,
    Sign,
    Trunc,
    Ceil,
    Round,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    FloorMod,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    Step,
    And,
    Or,
    Min,
    Max,
    Pow,
    Atan2,
    Dot3,
    Norm3,
    Cross3,
    MulAdd,
    Clamp,
    Select,
    TextureSize2D,
    TextureSize3D,
    IntBin,
    IntUn,
}

/// A pure expression's identity for common-subexpression elimination.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CseKey {
    pub(super) op: CseOp,
    pub(super) a: u16,
    pub(super) b: u16,
    pub(super) c: u16,
    pub(super) sampler: u8,
}

impl Hash for CseKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let packed = (u64::from(self.op as u8) << 56)
            | (u64::from(self.sampler) << 48)
            | (u64::from(self.a) << 32)
            | (u64::from(self.b) << 16)
            | u64::from(self.c);
        state.write_u64(packed);
    }
}

impl CseKey {
    pub(super) fn unary(op: CseOp, a: u16) -> Self {
        Self {
            op,
            a,
            b: 0,
            c: 0,
            sampler: 0,
        }
    }

    pub(super) fn binary(op: CseOp, a: u16, b: u16) -> Self {
        Self {
            op,
            a,
            b,
            c: 0,
            sampler: 0,
        }
    }

    /// Binary key for operations whose operand order cannot change their result bits.
    pub(super) fn comm(op: CseOp, a: u16, b: u16) -> Self {
        Self {
            op,
            a: a.min(b),
            b: a.max(b),
            c: 0,
            sampler: 0,
        }
    }

    pub(super) fn ternary(op: CseOp, a: u16, b: u16, c: u16) -> Self {
        Self {
            op,
            a,
            b,
            c,
            sampler: 0,
        }
    }

    /// Key for a `textureSize` query: the sampler and `lod` register identify the result.
    pub(super) fn texture_size(op: CseOp, sampler: u8, lod: u16) -> Self {
        Self {
            op,
            a: lod,
            b: 0,
            c: 0,
            sampler,
        }
    }

    /// Key for a raw integer binary op; the unused `sampler` byte holds its sub-opcode.
    pub(super) fn int_bin(op: IntBinOp, a: u16, b: u16) -> Self {
        let commutative = matches!(
            op,
            IntBinOp::Add
                | IntBinOp::Mul
                | IntBinOp::MinS
                | IntBinOp::MaxS
                | IntBinOp::MinU
                | IntBinOp::MaxU
                | IntBinOp::Eq
                | IntBinOp::Ne
        );
        let (a, b) = if commutative {
            (a.min(b), a.max(b))
        } else {
            (a, b)
        };
        Self {
            op: CseOp::IntBin,
            a,
            b,
            c: 0,
            sampler: op as u8,
        }
    }

    /// Key for a raw integer unary op; the unused `sampler` byte holds its sub-opcode.
    pub(super) fn int_un(op: IntUnOp, src: u16) -> Self {
        Self {
            op: CseOp::IntUn,
            a: src,
            b: 0,
            c: 0,
            sampler: op as u8,
        }
    }

    /// The key of `op` and the register it writes, if `op` is pure and unmasked.
    pub(super) fn of(op: &Op) -> Option<(CseKey, u16)> {
        use CseOp::*;
        let (key, dst) = match *op {
            Op::Neg { dst, src } => (CseKey::unary(Neg, src), dst),
            Op::Not { dst, src } => (CseKey::unary(Not, src), dst),
            Op::Sin { dst, src } => (CseKey::unary(Sin, src), dst),
            Op::Cos { dst, src } => (CseKey::unary(Cos, src), dst),
            Op::Tan { dst, src } => (CseKey::unary(Tan, src), dst),
            Op::Asin { dst, src } => (CseKey::unary(Asin, src), dst),
            Op::Acos { dst, src } => (CseKey::unary(Acos, src), dst),
            Op::Atan { dst, src } => (CseKey::unary(Atan, src), dst),
            Op::Sinh { dst, src } => (CseKey::unary(Sinh, src), dst),
            Op::Cosh { dst, src } => (CseKey::unary(Cosh, src), dst),
            Op::Tanh { dst, src } => (CseKey::unary(Tanh, src), dst),
            Op::Sqrt { dst, src } => (CseKey::unary(Sqrt, src), dst),
            Op::Rsqrt { dst, src } => (CseKey::unary(Rsqrt, src), dst),
            Op::Abs { dst, src } => (CseKey::unary(Abs, src), dst),
            Op::Floor { dst, src } => (CseKey::unary(Floor, src), dst),
            Op::Fract { dst, src } => (CseKey::unary(Fract, src), dst),
            Op::Exp { dst, src } => (CseKey::unary(Exp, src), dst),
            Op::Exp2 { dst, src } => (CseKey::unary(Exp2, src), dst),
            Op::Log { dst, src } => (CseKey::unary(Log, src), dst),
            Op::Log2 { dst, src } => (CseKey::unary(Log2, src), dst),
            Op::Sign { dst, src } => (CseKey::unary(Sign, src), dst),
            Op::Trunc { dst, src } => (CseKey::unary(Trunc, src), dst),
            Op::Ceil { dst, src } => (CseKey::unary(Ceil, src), dst),
            Op::Round { dst, src } => (CseKey::unary(Round, src), dst),
            Op::Add { dst, a, b } => (CseKey::comm(Add, a, b), dst),
            Op::Mul { dst, a, b } => (CseKey::comm(Mul, a, b), dst),
            Op::Min { dst, a, b } => (CseKey::binary(Min, a, b), dst),
            Op::Max { dst, a, b } => (CseKey::binary(Max, a, b), dst),
            Op::And { dst, a, b } => (CseKey::comm(And, a, b), dst),
            Op::Or { dst, a, b } => (CseKey::comm(Or, a, b), dst),
            Op::Eq { dst, a, b } => (CseKey::comm(Eq, a, b), dst),
            Op::Ne { dst, a, b } => (CseKey::comm(Ne, a, b), dst),
            Op::Dot3 { dst, a, b } => (CseKey::comm(Dot3, a, b), dst),
            Op::Norm3 { dst, src } => (CseKey::unary(Norm3, src), dst),
            Op::Cross3 { dst, a, b } => (CseKey::binary(Cross3, a, b), dst),
            Op::Sub { dst, a, b } => (CseKey::binary(Sub, a, b), dst),
            Op::Div { dst, a, b } => (CseKey::binary(Div, a, b), dst),
            Op::Mod { dst, a, b } => (CseKey::binary(Mod, a, b), dst),
            Op::FloorMod { dst, a, b } => (CseKey::binary(FloorMod, a, b), dst),
            Op::Lt { dst, a, b } => (CseKey::binary(Lt, a, b), dst),
            Op::Le { dst, a, b } => (CseKey::binary(Le, a, b), dst),
            Op::Gt { dst, a, b } => (CseKey::binary(Gt, a, b), dst),
            Op::Ge { dst, a, b } => (CseKey::binary(Ge, a, b), dst),
            Op::Step { dst, edge, x } => (CseKey::binary(Step, edge, x), dst),
            Op::Pow { dst, a, b } => (CseKey::binary(Pow, a, b), dst),
            Op::Atan2 { dst, y, x } => (CseKey::binary(Atan2, y, x), dst),
            Op::MulAdd { dst, a, b, c } => (CseKey::ternary(MulAdd, a.min(b), a.max(b), c), dst),
            Op::Clamp { dst, x, lo, hi } => (CseKey::ternary(Clamp, x, lo, hi), dst),
            Op::Select { dst, cond, t, f } => (CseKey::ternary(Select, cond, t, f), dst),
            Op::TextureSize2D { dst, sampler, lod } => {
                (CseKey::texture_size(TextureSize2D, sampler, lod), dst)
            }
            Op::TextureSize3D { dst, sampler, lod } => {
                (CseKey::texture_size(TextureSize3D, sampler, lod), dst)
            }
            Op::IntBin { dst, op, a, b } => (CseKey::int_bin(op, a, b), dst),
            Op::IntUn { dst, op, src } => (CseKey::int_un(op, src), dst),
            _ => return None,
        };
        Some((key, dst))
    }

    /// True if the expression reads `r`, directly or as part of a register range.
    pub(super) fn reads(self, r: u16) -> bool {
        let in_range = |base: u16| r >= base && r < base.saturating_add(3);
        match self.op {
            CseOp::Dot3 => in_range(self.a) || in_range(self.b),
            CseOp::Norm3 => in_range(self.a),
            CseOp::Cross3 => in_range(self.a) || in_range(self.b),
            CseOp::TextureSize2D | CseOp::TextureSize3D => self.a == r,
            _ => self.a == r || self.b == r || self.c == r,
        }
    }

    /// Registers the expression writes: `Norm3`/`Cross3` produce a contiguous vec3, and
    /// `textureSize` produces two or three dimensions.
    pub(super) fn dst_width(self) -> u16 {
        match self.op {
            CseOp::Norm3 | CseOp::Cross3 | CseOp::TextureSize3D => 3,
            CseOp::TextureSize2D => 2,
            _ => 1,
        }
    }

    /// True if any register the expression writes is one of its own inputs.
    pub(super) fn reads_dst(self, dst: u16) -> bool {
        (0..self.dst_width()).any(|k| self.reads(dst.wrapping_add(k)))
    }

    /// Visits every register the expression reads, expanding vec3 ranges like `reads` does.
    pub(super) fn for_each_read_reg(self, mut f: impl FnMut(u16)) {
        match self.op {
            CseOp::Dot3 | CseOp::Cross3 => {
                for_each_lane3(self.a, &mut f);
                for_each_lane3(self.b, &mut f);
            }
            CseOp::Norm3 => for_each_lane3(self.a, &mut f),
            CseOp::TextureSize2D | CseOp::TextureSize3D => f(self.a),
            _ => {
                f(self.a);
                f(self.b);
                f(self.c);
            }
        }
    }
}

/// Visits `base..base + 3` clipped to the register space, matching `CseKey::reads`' range test.
pub(super) fn for_each_lane3(base: u16, f: &mut impl FnMut(u16)) {
    let end = base.saturating_add(3);
    let mut r = base;
    while r < end {
        f(r);
        match r.checked_add(1) {
            Some(next) => r = next,
            None => break,
        }
    }
}

/// Visits the `width` registers an expression writes at `dst`, matching `invalidate`'s range.
pub(super) fn for_each_dst_reg(dst: u16, width: u16, f: &mut impl FnMut(u16)) {
    let end = dst.saturating_add(width);
    let mut r = dst;
    while r < end {
        f(r);
        match r.checked_add(1) {
            Some(next) => r = next,
            None => break,
        }
    }
}

/// Most register dependencies one available expression records: six vec3 inputs plus three
/// outputs.
pub(super) const CSE_DEPS: usize = 9;

/// One available expression: the register holding it plus the write version of every register it
/// reads or writes, so a later write invalidates it in O(1) instead of scanning the whole map.
#[derive(Clone, Copy)]
pub(super) struct CseEntry {
    pub(super) dst: u16,
    pub(super) epoch: u32,
    pub(super) vers: [u32; CSE_DEPS],
}

impl CseEntry {
    pub(super) fn new(key: CseKey, dst: u16, ver: &[u32], epoch: u32) -> Self {
        let mut vers = [0u32; CSE_DEPS];
        let mut slot = 0usize;
        let mut too_wide = false;
        let mut push = |r: u16| {
            if slot < CSE_DEPS {
                vers[slot] = ver.get(r as usize).copied().unwrap_or(0);
            } else {
                too_wide = true;
            }
            slot += 1;
        };
        key.for_each_read_reg(&mut push);
        for_each_dst_reg(dst, key.dst_width(), &mut push);
        Self {
            dst,
            epoch: if too_wide { 0 } else { epoch },
            vers,
        }
    }

    /// True while no register the expression reads or holds has been written since it was found.
    pub(super) fn valid(&self, key: CseKey, ver: &[u32]) -> bool {
        let mut slot = 0usize;
        let mut ok = true;
        let mut check = |r: u16| {
            if slot < CSE_DEPS {
                ok &= ver.get(r as usize).copied().unwrap_or(0) == self.vers[slot];
            } else {
                ok = false;
            }
            slot += 1;
        };
        key.for_each_read_reg(&mut check);
        for_each_dst_reg(self.dst, key.dst_width(), &mut check);
        ok && slot <= CSE_DEPS
    }
}

/// Bumps the write version of every register `op` writes, invalidating stamped entries.
pub(super) fn bump_writes(op: &Op, ver: &mut [u32]) {
    op.bump_writes_into(ver);
}

/// Bumps the write version of the contiguous `dst..dst + width` range a pure `CseKey` writes,
/// matching `op_writes!` without re-matching the op.
pub(super) fn bump_cse_writes(dst: u16, width: u16, ver: &mut [u32]) {
    for k in 0..width {
        bump_reg(ver, dst.wrapping_add(k));
    }
}

/// Replaces a pure expression that recomputes one already available in the same straight-line
/// block with a `Mov` of the earlier result.
#[inline(never)]
#[optimize(size)]
pub(super) fn eliminate_common_subexprs(
    ops: &mut [Op],
    num_regs: usize,
    scratch: &mut Scratch,
) -> bool {
    let Scratch {
        ver,
        cse,
        targets,
        control,
        ..
    } = scratch;
    let (has_targets, has_control, _) = scan_targets_and_control(ops, targets, control);
    let check_blocks = has_targets || has_control;
    ver.clear();
    ver.resize(num_regs, 0);
    cse.clear();
    let mut changed = false;
    let mut epoch = 1u32;
    for (i, op) in ops.iter_mut().enumerate() {
        if check_blocks && ((has_targets && targets[i]) || (has_control && control[i])) {
            epoch += 1;
        }
        let Some((key, dst)) = CseKey::of(op) else {
            bump_writes(op, ver);
            continue;
        };
        let width = key.dst_width();
        match cse.entry(key) {
            Entry::Occupied(mut slot) => {
                let entry = *slot.get();
                if entry.epoch == epoch && entry.valid(key, ver) {
                    let prev_dst = entry.dst;
                    let safe =
                        width == 1 || prev_dst >= dst || prev_dst.saturating_add(width) <= dst;
                    if safe {
                        *op = if width == 1 {
                            Op::Mov { dst, src: prev_dst }
                        } else {
                            Op::VecMov {
                                count: width as u8,
                                dst,
                                src: prev_dst,
                            }
                        };
                        bump_cse_writes(dst, width, ver);
                        changed = true;
                        continue;
                    }
                }
                bump_cse_writes(dst, width, ver);
                // An op that overwrites one of its own inputs leaves `dst` holding a value the
                // key no longer describes, so it cannot stand in for a later copy of it.
                if !key.reads_dst(dst) {
                    *slot.get_mut() = CseEntry::new(key, dst, ver, epoch);
                }
            }
            Entry::Vacant(slot) => {
                bump_cse_writes(dst, width, ver);
                if !key.reads_dst(dst) {
                    slot.insert(CseEntry::new(key, dst, ver, epoch));
                }
            }
        }
    }
    changed
}
