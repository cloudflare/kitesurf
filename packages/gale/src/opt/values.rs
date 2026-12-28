// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Values in the main pass: simpler forms, what a branch proves, limits of integers, and loads and
//! stores.
use super::ir::*;
use super::memory::*;
use super::state::*;
use super::walk::Walk;
use crate::emit::{F64, I32, I64};

const EQZ: u8 = 0x45;
const EQ: u8 = 0x46;
const NE: u8 = 0x47;
const LT_S: u8 = 0x48;
const LT_U: u8 = 0x49;
const GE_S: u8 = 0x4E;
const GE_U: u8 = 0x4F;
const ADD: u8 = 0x6A;
const SUB: u8 = 0x6B;
const MUL: u8 = 0x6C;
const AND: u8 = 0x71;
const OR: u8 = 0x72;
const XOR: u8 = 0x73;
const SHL: u8 = 0x74;
const SHR_U: u8 = 0x76;
const EQ64: u8 = 0x51;
const NE64: u8 = 0x52;
const LT_S64: u8 = 0x53;
const LT_U64: u8 = 0x54;
const ADD64: u8 = 0x7C;
const SUB64: u8 = 0x7D;
const MUL64: u8 = 0x7E;
const AND64: u8 = 0x83;
const OR64: u8 = 0x84;
const XOR64: u8 = 0x85;
const SHL64: u8 = 0x86;
const SHR_U64: u8 = 0x88;
const WRAP: u8 = 0xA7;
const WIDEN_S: u8 = 0xAC;
const WIDEN_U: u8 = 0xAD;
const TO_F: u8 = 0xB7;
const BITS_OF_F: u8 = 0xBD;
const F_OF_BITS: u8 = 0xBF;

const LEAST: i64 = i32::MIN as i64;
const MOST: i64 = i32::MAX as i64;

/// The integer comparison that is true when `op` is false. Floats stay out because of NaN.
fn invert(op: u8) -> Option<u8> {
    Some(match op {
        0x46 => NE,
        NE => EQ,
        LT_S => GE_S,
        GE_S => LT_S,
        LT_U => GE_U,
        GE_U => LT_U,
        0x4A => 0x4C,
        0x4C => 0x4A,
        0x4B => 0x4D,
        0x4D => 0x4B,
        EQ64 => NE64,
        NE64 => EQ64,
        0x53 => 0x59,
        0x59 => 0x53,
        0x54 => 0x5A,
        0x5A => 0x54,
        0x55 => 0x57,
        0x57 => 0x55,
        0x56 => 0x58,
        0x58 => 0x56,
        _ => return None,
    })
}
fn commutes(op: u8) -> bool {
    matches!(
        op,
        EQ | EQ64 | ADD | MUL | AND | OR | XOR | ADD64 | MUL64 | AND64 | OR64 | 0x85
    )
}
/// The value of an instruction with constant arguments. Doubles are left alone, so that nobody has
/// to think about NaN.
fn fold(op: u8, a: u64, b: u64) -> Option<u64> {
    let (x, y) = (a as u32, b as u32);
    let (sx, sy) = (x as i32, y as i32);
    let (sa, sb) = (a as i64, b as i64);
    Some(match op {
        EQ => u64::from(x == y),
        LT_S => u64::from(sx < sy),
        LT_U => u64::from(x < y),
        ADD => x.wrapping_add(y).into(),
        SUB => x.wrapping_sub(y).into(),
        MUL => x.wrapping_mul(y).into(),
        AND => (x & y).into(),
        OR => (x | y).into(),
        XOR => (x ^ y).into(),
        SHL => x.wrapping_shl(y).into(),
        0x75 => (sx.wrapping_shr(y) as u32).into(),
        SHR_U => x.wrapping_shr(y).into(),
        0x77 => x.rotate_left(y & 31).into(),
        0x78 => x.rotate_right(y & 31).into(),
        EQ64 => u64::from(a == b),
        LT_S64 => u64::from(sa < sb),
        LT_U64 => u64::from(a < b),
        ADD64 => a.wrapping_add(b),
        SUB64 => a.wrapping_sub(b),
        MUL64 => a.wrapping_mul(b),
        AND64 => a & b,
        OR64 => a | b,
        0x85 => a ^ b,
        0x86 => a.wrapping_shl(b as u32),
        0x87 => sa.wrapping_shr(b as u32) as u64,
        SHR_U64 => a.wrapping_shr(b as u32),
        _ => return None,
    })
}

impl Walk<'_> {
    pub(super) fn number(&mut self, ty: u8, imm: u64) -> Id {
        self.float(Op::Const, ty, imm, &[])
    }
    fn one(&mut self, op: u8, a: Id) -> Id {
        let ty = type_of(op).unwrap_or(I32);
        self.pure(Op::One(op), ty, 0, &[a])
    }
    pub(super) fn two(&mut self, op: u8, a: Id, b: Id) -> Id {
        let ty = type_of(op).unwrap_or(I32);
        self.pure(Op::Two(op), ty, 0, &[a, b])
    }
    /// The arguments of a value that is made by this instruction.
    fn is_one(&self, v: Id, op: u8) -> Option<Id> {
        (self.g.node(v).op == Op::One(op)).then(|| self.st.facts.find(self.g.args(v)[0]))
    }
    fn is_two(&self, v: Id, op: u8) -> Option<(Id, Id)> {
        let find = |a: Id| self.st.facts.find(a);
        (self.g.node(v).op == Op::Two(op))
            .then(|| (find(self.g.args(v)[0]), find(self.g.args(v)[1])))
    }
    /// Whether a value is 0 or 1.
    fn is_truth(&self, v: Id) -> bool {
        let n = self.g.node(v);
        match n.op {
            Op::Const => n.imm < 2,
            Op::One(op) => op == EQZ || op == 0x50,
            Op::Two(AND | OR) => self.g.args(v).iter().all(|&a| self.is_truth(a)),
            Op::Two(op) => matches!(op, 0x46..=0x4F | 0x51..=0x5A | 0x61..=0x66),
            _ => false,
        }
    }
    /// The simplest value that equals this one here.
    pub(super) fn pure(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let known = |v: Id| self.g.constant(v);
        let better = match (op, args) {
            (Op::One(op), &[a]) => match known(a) {
                Some(c) => self.fold_one(op, c),
                None => self.simpler_one(op, a),
            },
            (Op::Two(op), &[a, b]) => match (known(a), known(b)) {
                (Some(x), Some(y)) if fold(op, x, y).is_some() => {
                    fold(op, x, y).map(|c| self.number(ty, c))
                }
                _ => return self.simpler_two(op, ty, a, b),
            },
            (Op::Cut(0x02), &[a]) => self.is_one(a, TO_F),
            (Op::Select, &[a, b, c]) => match known(c) {
                Some(c) => Some(if c as u32 != 0 { a } else { b }),
                None if a == b => Some(a),
                None => {
                    if ty == I32 && self.is_truth(c) {
                        match (known(a), known(b)) {
                            (Some(1), Some(0)) => Some(c),
                            (Some(0), Some(1)) => Some(self.one(EQZ, c)),
                            _ => self
                                .is_one(c, EQZ)
                                .map(|c| self.pure(op, ty, 0, &[b, a, c])),
                        }
                    } else {
                        self.is_one(c, EQZ)
                            .map(|c| self.pure(op, ty, 0, &[b, a, c]))
                    }
                }
            },
            _ => None,
        };
        better.unwrap_or_else(|| self.float(op, ty, imm, args))
    }
    fn fold_one(&mut self, op: u8, c: u64) -> Option<Id> {
        let (ty, v) = match op {
            EQZ => (I32, u64::from(c as u32 == 0)),
            0x50 => (I32, u64::from(c == 0)),
            WRAP => (I32, u64::from(c as u32)),
            WIDEN_S => (I64, i64::from(c as u32 as i32) as u64),
            WIDEN_U => (I64, u64::from(c as u32)),
            TO_F => (F64, f64::from(c as u32 as i32).to_bits()),
            BITS_OF_F => (I64, c),
            F_OF_BITS => (F64, c),
            _ => return None,
        };
        Some(self.number(ty, v))
    }
    fn simpler_one(&mut self, op: u8, a: Id) -> Option<Id> {
        match op {
            EQZ => {
                if let Some(x) = self.is_one(a, EQZ) {
                    return self.is_truth(x).then_some(x);
                }
                if let Some((x, y)) = self.is_two(a, OR)
                    && let Some(k) = self.g.constant(x).or_else(|| self.g.constant(y))
                {
                    if k as u32 != 0 {
                        return Some(self.number(I32, 0));
                    }
                    let other = if self.g.constant(x).is_some() { y } else { x };
                    return Some(self.one(EQZ, other));
                }
                let Op::Two(op) = self.g.node(a).op else {
                    return None;
                };
                let flipped = invert(op)?;
                let (x, y) = self.is_two(a, op)?;
                Some(self.float(Op::Two(flipped), I32, 0, &[x, y]))
            }
            0x50 => {
                if let Some(x) = self.is_one(a, WIDEN_S).or(self.is_one(a, WIDEN_U)) {
                    return Some(self.one(EQZ, x));
                }
                if let Some((x, y)) = self.is_two(a, OR64)
                    && let Some(k) = self.g.constant(x).or_else(|| self.g.constant(y))
                {
                    if k != 0 {
                        return Some(self.number(I32, 0));
                    }
                    let other = if self.g.constant(x).is_some() { y } else { x };
                    return Some(self.one(0x50, other));
                }
                None
            }
            WRAP => {
                if let Some(x) = self.is_one(a, WIDEN_S).or(self.is_one(a, WIDEN_U)) {
                    return Some(x);
                }
                // The lower half of a result needs the lower halves only.
                let half = |op: u8| match op {
                    ADD64 => Some(ADD),
                    SUB64 => Some(SUB),
                    MUL64 => Some(MUL),
                    AND64 => Some(AND),
                    OR64 => Some(OR),
                    XOR64 => Some(XOR),
                    _ => None,
                };
                if let Some((x, tag)) = self.is_two(a, OR64)
                    && let Some(tag) = self.g.constant(tag)
                    && tag as u32 == 0
                {
                    return Some(self.one(WRAP, x));
                }
                if let Some((x, tag)) = self.is_two(a, XOR64)
                    && let Some(tag) = self.g.constant(tag)
                    && tag as u32 == 0
                {
                    return Some(self.one(WRAP, x));
                }
                if let Some((x, k)) = self.is_two(a, AND64)
                    && let Some(k) = self.g.constant(k)
                    && k as u32 == u32::MAX
                {
                    return Some(self.one(WRAP, x));
                }
                if let Some((x, k)) = self.is_two(a, SHR_U64)
                    && let Some(k) = self.g.constant(k)
                {
                    let s = (k & 63) as u32;
                    if let Some(x) = self.is_one(x, WIDEN_U) {
                        if s >= 32 {
                            return Some(self.number(I32, 0));
                        }
                        let c = self.number(I32, u64::from(s));
                        return Some(self.two(SHR_U, x, c));
                    }
                    if s >= 32
                        && let Some(x) = self.is_one(x, WIDEN_S)
                    {
                        let sign = self.number(I32, 31);
                        let sign = self.two(0x75, x, sign);
                        if s == 32 {
                            return Some(sign);
                        }
                        let by = self.number(I32, u64::from(s - 32));
                        return Some(self.two(SHR_U, sign, by));
                    }
                }
                if let Some((x, k)) = self.is_two(a, SHL64)
                    && let Some(k) = self.g.constant(k)
                {
                    let s = (k & 63) as u32;
                    if s >= 32 {
                        return Some(self.number(I32, 0));
                    }
                    let x = self.one(WRAP, x);
                    let c = self.number(I32, u64::from(s));
                    return Some(self.two(SHL, x, c));
                }
                let Op::Two(op) = self.g.node(a).op else {
                    return None;
                };
                let (x, y) = self.is_two(a, op)?;
                let op = half(op)?;
                let (x, y) = (self.one(WRAP, x), self.one(WRAP, y));
                Some(self.two(op, x, y))
            }
            BITS_OF_F => self.is_one(a, F_OF_BITS),
            F_OF_BITS => self.is_one(a, BITS_OF_F),
            _ => None,
        }
    }
    fn simpler_two(&mut self, op: u8, ty: u8, a: Id, b: Id) -> Id {
        // Few forms, so that equal conditions look the same: `x < y`, `x == y` and `!`.
        let not = |s: &mut Self, op: u8, a: Id, b: Id| {
            let v = s.two(op, a, b);
            s.one(EQZ, v)
        };
        match op {
            0x47 => return not(self, EQ, a, b),
            0x52 => return not(self, EQ64, a, b),
            0x62 => return not(self, 0x61, a, b),
            0x4A => return self.two(LT_S, b, a),
            0x4B => return self.two(LT_U, b, a),
            0x4C => return not(self, LT_S, b, a),
            0x4D => return not(self, LT_U, b, a),
            0x4E => return not(self, LT_S, a, b),
            0x4F => return not(self, LT_U, a, b),
            0x55 => return self.two(LT_S64, b, a),
            0x56 => return self.two(LT_U64, b, a),
            0x57 => return not(self, LT_S64, b, a),
            0x58 => return not(self, LT_U64, b, a),
            0x59 => return not(self, LT_S64, a, b),
            0x5A => return not(self, LT_U64, a, b),
            _ => {}
        }
        let (mut a, mut b) = (a, b);
        if commutes(op) && (self.g.constant(a).is_some() || (self.g.constant(b).is_none() && a > b))
        {
            (a, b) = (b, a);
        }
        let better = match self.g.constant(b) {
            Some(c) => self.with_constant(op, a, c),
            None => self.with_value(op, a, b),
        };
        better.unwrap_or_else(|| self.float(Op::Two(op), ty, 0, &[a, b]))
    }
    /// Simplifies `a op c`.
    fn with_constant(&mut self, op: u8, a: Id, c: u64) -> Option<Id> {
        let c32 = c as u32;
        match op {
            ADD | SUB | OR | XOR if c32 == 0 => return Some(a),
            SHL | 0x75..=0x78 if c32 & 31 == 0 => return Some(a),
            ADD64 | SUB64 | OR64 | 0x85 if c == 0 => return Some(a),
            0x86..=0x88 if c & 63 == 0 => return Some(a),
            AND if c32 == 0 => return Some(self.number(I32, 0)),
            AND if c32 == u32::MAX => return Some(a),
            OR if c32 == 1 && self.is_truth(a) => return Some(self.number(I32, 1)),
            AND if c32 == 1 && self.is_truth(a) => return Some(a),
            OR if c32 == u32::MAX => return Some(self.number(I32, u64::from(u32::MAX))),
            AND64 if c == 0 => return Some(self.number(I64, 0)),
            AND64 if c == u64::MAX => return Some(a),
            AND64 if c as u32 == u32::MAX && self.is_one(a, WIDEN_U).is_some() => return Some(a),
            OR64 if c == u64::MAX => return Some(self.number(I64, u64::MAX)),
            OR64 if c as u32 == u32::MAX && self.is_one(a, WIDEN_U).is_some() => {
                return Some(self.number(I64, c));
            }
            MUL if c32 == 1 => return Some(a),
            MUL if c32 == 0 => return Some(self.number(I32, 0)),
            MUL if c32 > 1 && c32.is_power_of_two() => {
                let s = self.number(I32, u64::from(c32.trailing_zeros()));
                return Some(self.two(SHL, a, s));
            }
            MUL64 if c == 1 => return Some(a),
            MUL64 if c == 0 => return Some(self.number(I64, 0)),
            MUL64 if c > 1 && c.is_power_of_two() => {
                let s = self.number(I64, u64::from(c.trailing_zeros()));
                return Some(self.two(SHL64, a, s));
            }
            _ => {}
        }
        match op {
            AND => {
                // An earlier load of the same flags does, when only other bits can have changed.
                let older = self.similar.get(&a).and_then(|list| {
                    let fits = |x: &&(Id, u32)| x.1 & c32 == 0;
                    list.iter().find(fits).map(|x| x.0)
                });
                if let Some(v) = older {
                    let c = self.number(I32, c);
                    return Some(self.two(AND, v, c));
                }
                // A mask that holds every possible bit of the value changes nothing.
                let (low, high) = self.limits(a);
                if low >= 0 && low <= high {
                    let bits = 32 - (high as u32).leading_zeros();
                    let mask = if bits == 0 { 0 } else { (1u32 << bits) - 1 };
                    if (c32 & mask) == mask {
                        return Some(a);
                    }
                }
                if let Some((_, k)) = self.is_two(a, SHL)
                    && let Some(k) = self.g.constant(k)
                {
                    let k = k as u32 & 31;
                    if k != 0 && c32 & ((1u32 << k) - 1) == c32 {
                        return Some(self.number(I32, 0));
                    }
                    if k != 0 && (c32 | ((1u32 << k) - 1)) == u32::MAX {
                        return Some(a);
                    }
                }
                if let Some((x, k)) = self.is_two(a, OR)
                    && let Some(k) = self.g.constant(k)
                {
                    let k = k as u32;
                    if (k & c32) == c32 {
                        return Some(self.number(I32, u64::from(c32)));
                    }
                    if (k & c32) == 0 {
                        let c = self.number(I32, u64::from(c32));
                        return Some(self.two(AND, x, c));
                    }
                }
                let (x, k) = self.is_two(a, AND)?;
                let k = self.g.constant(k)?;
                let k = self.number(I32, k & c);
                Some(self.two(AND, x, k))
            }
            EQ => {
                let among = self.st.facts.among.get(&a);
                if among.is_some_and(|set| !set.contains(&c)) {
                    return Some(self.number(I32, 0));
                }
                // Move a constant offset to the other side of the comparison.
                if let Some((x, k)) = self.is_two(a, ADD)
                    && let Some(k) = self.g.constant(k)
                {
                    let c = self.number(I32, u64::from(c32.wrapping_sub(k as u32)));
                    return Some(self.two(EQ, x, c));
                }
                if let Some((x, k)) = self.is_two(a, SUB)
                    && let Some(k) = self.g.constant(k)
                {
                    let c = self.number(I32, u64::from(c32.wrapping_add(k as u32)));
                    return Some(self.two(EQ, x, c));
                }
                if c32 == 0 {
                    return Some(self.one(EQZ, a));
                }
                if c32 == 1 && self.is_truth(a) {
                    return Some(a);
                }
                if let Some((_, k)) = self.is_two(a, OR)
                    && let Some(k) = self.g.constant(k)
                    && (c32 & k as u32) != k as u32
                {
                    return Some(self.number(I32, 0));
                }
                if let Some((_, k)) = self.is_two(a, AND)
                    && let Some(k) = self.g.constant(k)
                    && c32 & !(k as u32) != 0
                {
                    return Some(self.number(I32, 0));
                }
                let (low, high) = self.limits(a);
                let c = i64::from(c32 as i32);
                (c < low || c > high).then(|| self.number(I32, 0))
            }
            EQ64 => {
                if let Some(high) = self.high_bits(a, 8)
                    && high != c >> 32
                {
                    return Some(self.number(I32, 0));
                }
                if let Some(x) = self.is_one(a, WIDEN_U) {
                    return Some(if c >> 32 != 0 {
                        self.number(I32, 0)
                    } else {
                        let low = self.number(I32, u64::from(c32));
                        self.two(EQ, x, low)
                    });
                }
                if let Some(x) = self.is_one(a, WIDEN_S) {
                    let low = c as u32 as i32 as i64 as u64;
                    return Some(if low != c {
                        self.number(I32, 0)
                    } else {
                        let low = self.number(I32, u64::from(c32));
                        self.two(EQ, x, low)
                    });
                }
                // A tag and a number: the tag decides, or the number does.
                let (x, tag) = self.is_two(a, OR64)?;
                let (x, tag) = (self.is_one(x, WIDEN_U)?, self.g.constant(tag)?);
                if tag >> 32 != c >> 32 {
                    return Some(self.number(I32, 0));
                }
                if tag as u32 != 0 {
                    if (c32 & tag as u32) != tag as u32 {
                        return Some(self.number(I32, 0));
                    }
                    return None;
                }
                let low = self.number(I32, u64::from(c32));
                Some(self.two(EQ, x, low))
            }
            LT_S => {
                let (low, high) = self.limits(a);
                let c = i64::from(c32 as i32);
                self.decided(high < c, low >= c)
            }
            GE_S => {
                let (low, high) = self.limits(a);
                let c = i64::from(c32 as i32);
                self.decided(low >= c, high < c)
            }
            LT_U => {
                if c32 == 0 {
                    return Some(self.number(I32, 0));
                }
                if let Some((_, k)) = self.is_two(a, OR)
                    && let Some(k) = self.g.constant(k)
                    && k as u32 >= c32
                {
                    return Some(self.number(I32, 0));
                }
                if c32.is_power_of_two()
                    && let Some((x, k)) = self.is_two(a, OR)
                    && let Some(k) = self.g.constant(k)
                    && (k as u32) < c32
                {
                    let c = self.number(I32, u64::from(c32));
                    return Some(self.two(LT_U, x, c));
                }
                let (low, high) = self.limits(a);
                self.decided(low >= 0 && high < i64::from(c32), low >= i64::from(c32))
            }
            GE_U if c32 == 0 => Some(self.number(I32, 1)),
            LT_S64 => {
                let s = c as i64;
                if let Some(x) = self.is_one(a, WIDEN_S) {
                    if s > MOST {
                        return Some(self.number(I32, 1));
                    }
                    if s <= LEAST {
                        return Some(self.number(I32, 0));
                    }
                    let k = self.number(I32, u64::from(c32));
                    return Some(self.two(LT_S, x, k));
                }
                if let Some(x) = self.is_one(a, WIDEN_U) {
                    if s <= 0 {
                        return Some(self.number(I32, 0));
                    }
                    if s > 0xFFFF_FFFF {
                        return Some(self.number(I32, 1));
                    }
                    let k = self.number(I32, u64::from(c32));
                    return Some(self.two(LT_U, x, k));
                }
                None
            }
            LT_U64 => {
                if c == 0 {
                    return Some(self.number(I32, 0));
                }
                if let Some(high) = self.high_bits(a, 8)
                    && high != c >> 32
                {
                    return Some(self.number(I32, u64::from(high < c >> 32)));
                }
                if let Some(x) = self.is_one(a, WIDEN_U) {
                    if c > 0xFFFF_FFFF {
                        return Some(self.number(I32, 1));
                    }
                    let k = self.number(I32, u64::from(c32));
                    return Some(self.two(LT_U, x, k));
                }
                let (x, tag) = self.is_two(a, OR64)?;
                let x = self.is_one(x, WIDEN_U)?;
                let tag = self.g.constant(tag)?;
                let hi = self.unsigned_high(x);
                let bits = 32 - hi.leading_zeros();
                let mask = if bits == 0 { 0 } else { (1u64 << bits) - 1 };
                self.decided((tag | mask) < c, tag >= c)
            }
            SHR_U64 => {
                let s = c & 63;
                if let Some(x) = self.is_one(a, WIDEN_U) {
                    return Some(if s >= 32 {
                        self.number(I64, 0)
                    } else {
                        let by = self.number(I32, s);
                        let shr = self.two(SHR_U, x, by);
                        self.one(WIDEN_U, shr)
                    });
                }
                if s >= 32
                    && let Some(high) = self.high_bits(a, 8)
                {
                    return Some(self.number(I64, high >> (s - 32)));
                }
                let (x, k) = self.is_two(a, SHR_U64)?;
                let k = self.g.constant(k)?;
                let (k1, k2) = ((k & 63) as u32, s as u32);
                if k1 + k2 >= 64 {
                    return Some(self.number(I64, 0));
                }
                let k = self.number(I64, u64::from(k1 + k2));
                Some(self.two(SHR_U64, x, k))
            }
            ADD => {
                if let Some((x, k)) = self.is_two(a, ADD)
                    && let Some(k) = self.g.constant(k)
                {
                    let k = self.number(I32, u64::from((k as u32).wrapping_add(c32)));
                    return Some(self.two(ADD, x, k));
                }
                let (x, k) = self.is_two(a, SUB)?;
                let k = self.g.constant(k)?;
                let k = self.number(I32, u64::from(c32.wrapping_sub(k as u32)));
                Some(self.two(ADD, x, k))
            }
            SUB => {
                if let Some((x, k)) = self.is_two(a, SUB)
                    && let Some(k) = self.g.constant(k)
                {
                    let k = self.number(I32, u64::from((k as u32).wrapping_add(c32)));
                    return Some(self.two(SUB, x, k));
                }
                let (x, k) = self.is_two(a, ADD)?;
                let k = self.g.constant(k)?;
                let k = self.number(I32, u64::from((k as u32).wrapping_sub(c32)));
                Some(self.two(ADD, x, k))
            }
            OR => {
                if let Some((_, k)) = self.is_two(a, AND)
                    && let Some(k) = self.g.constant(k)
                    && (k as u32 & c32) == k as u32
                {
                    return Some(self.number(I32, u64::from(c32)));
                }
                let (x, k) = self.is_two(a, OR)?;
                let k = self.g.constant(k)?;
                let k = self.number(I32, u64::from((k as u32) | c32));
                Some(self.two(OR, x, k))
            }
            XOR => {
                let (x, k) = self.is_two(a, XOR)?;
                let k = self.g.constant(k)?;
                let k = self.number(I32, u64::from((k as u32) ^ c32));
                Some(self.two(XOR, x, k))
            }
            SHL | SHR_U => {
                let (x, k) = self.is_two(a, op)?;
                let k = self.g.constant(k)?;
                let (k1, k2) = ((k as u32) & 31, c32 & 31);
                if k1 + k2 >= 32 {
                    return Some(self.number(I32, 0));
                }
                let k = self.number(I32, u64::from(k1 + k2));
                Some(self.two(op, x, k))
            }
            0x75 => {
                let (x, k) = self.is_two(a, 0x75)?;
                let k = self.g.constant(k)?;
                let (k1, k2) = ((k as u32) & 31, c32 & 31);
                let k = self.number(I32, u64::from((k1 + k2).min(31)));
                Some(self.two(0x75, x, k))
            }
            ADD64 => {
                if let Some((w, tag)) = self.is_two(a, OR64)
                    && let Some(tag) = self.g.constant(tag)
                    && tag as u32 == 0
                    && c as u32 == 0
                    && self.is_one(w, WIDEN_U).is_some()
                {
                    let tag = self.number(I64, tag.wrapping_add(c));
                    return Some(self.two(OR64, w, tag));
                }
                if c as u32 == 0 && self.is_one(a, WIDEN_U).is_some() {
                    let k = self.number(I64, c);
                    return Some(self.two(OR64, a, k));
                }
                let (x, k) = self.is_two(a, ADD64)?;
                let k = self.g.constant(k)?;
                let k = self.number(I64, k.wrapping_add(c));
                Some(self.two(ADD64, x, k))
            }
            AND64 => {
                if let Some(x) = self.is_one(a, WIDEN_U) {
                    let low = self.number(I32, u64::from(c32));
                    let and = self.two(AND, x, low);
                    return Some(self.one(WIDEN_U, and));
                }
                if c >> 32 == 0 {
                    let low = self.number(I32, u64::from(c32));
                    let narrow = self.one(WRAP, a);
                    let and = self.two(AND, narrow, low);
                    return Some(self.one(WIDEN_U, and));
                }
                if let Some((x, k)) = self.is_two(a, OR64)
                    && let Some(k) = self.g.constant(k)
                {
                    if (k & c) == c {
                        return Some(self.number(I64, c));
                    }
                    if (k & c) == 0 {
                        let c = self.number(I64, c);
                        return Some(self.two(AND64, x, c));
                    }
                }
                let (x, k) = self.is_two(a, AND64)?;
                let k = self.g.constant(k)?;
                let k = self.number(I64, k & c);
                Some(self.two(AND64, x, k))
            }
            OR64 => {
                if let Some((_, k)) = self.is_two(a, AND64)
                    && let Some(k) = self.g.constant(k)
                    && (k & c) == k
                {
                    return Some(self.number(I64, c));
                }
                let (x, k) = self.is_two(a, OR64)?;
                let k = self.g.constant(k)?;
                let k = self.number(I64, k | c);
                Some(self.two(OR64, x, k))
            }
            XOR64 => {
                let (x, k) = self.is_two(a, XOR64)?;
                let k = self.g.constant(k)?;
                let k = self.number(I64, k ^ c);
                Some(self.two(XOR64, x, k))
            }
            SHL64 => {
                let (x, k) = self.is_two(a, SHL64)?;
                let k = self.g.constant(k)?;
                let (k1, k2) = ((k & 63) as u32, (c & 63) as u32);
                if k1 + k2 >= 64 {
                    return Some(self.number(I64, 0));
                }
                let k = self.number(I64, u64::from(k1 + k2));
                Some(self.two(SHL64, x, k))
            }
            _ => None,
        }
    }
    fn decided(&mut self, yes: bool, no: bool) -> Option<Id> {
        (yes || no).then(|| self.number(I32, yes.into()))
    }
    /// Simplifies `a op b` where `b` is no constant.
    fn with_value(&mut self, op: u8, a: Id, b: Id) -> Option<Id> {
        if a == b {
            match op {
                AND | OR | AND64 | OR64 => return Some(a),
                EQ | EQ64 | GE_S | GE_U | 0x4C | 0x4D | 0x57 | 0x58 | 0x59 | 0x5A => {
                    return Some(self.number(I32, 1));
                }
                LT_S | LT_U | LT_S64 | LT_U64 | 0x4A | 0x4B | 0x55 | 0x56 | SUB | XOR | NE
                | NE64 => return Some(self.number(I32, 0)),
                SUB64 | 0x85 => return Some(self.number(I64, 0)),
                _ => {}
            }
        }
        match op {
            ADD => {
                if let Some((x, y)) = self.is_two(a, SUB)
                    && y == b
                {
                    return Some(x);
                }
                if let Some((x, y)) = self.is_two(b, SUB)
                    && y == a
                {
                    return Some(x);
                }
                None
            }
            ADD64 => {
                if let Some((x, y)) = self.is_two(a, SUB64)
                    && y == b
                {
                    return Some(x);
                }
                if let Some((x, y)) = self.is_two(b, SUB64)
                    && y == a
                {
                    return Some(x);
                }
                None
            }
            SUB => {
                if let Some((x, y)) = self.is_two(a, ADD) {
                    if y == b {
                        return Some(x);
                    }
                    if x == b {
                        return Some(y);
                    }
                }
                if let Some((x, y)) = self.is_two(b, SUB)
                    && x == a
                {
                    return Some(y);
                }
                None
            }
            SUB64 => {
                if let Some((x, y)) = self.is_two(a, ADD64) {
                    if y == b {
                        return Some(x);
                    }
                    if x == b {
                        return Some(y);
                    }
                }
                if let Some((x, y)) = self.is_two(b, SUB64)
                    && x == a
                {
                    return Some(y);
                }
                None
            }
            XOR => {
                if let Some((x, y)) = self.is_two(a, XOR) {
                    if y == b {
                        return Some(x);
                    }
                    if x == b {
                        return Some(y);
                    }
                }
                if let Some((x, y)) = self.is_two(b, XOR) {
                    if y == a {
                        return Some(x);
                    }
                    if x == a {
                        return Some(y);
                    }
                }
                None
            }
            XOR64 => {
                if let Some((x, y)) = self.is_two(a, XOR64) {
                    if y == b {
                        return Some(x);
                    }
                    if x == b {
                        return Some(y);
                    }
                }
                if let Some((x, y)) = self.is_two(b, XOR64) {
                    if y == a {
                        return Some(x);
                    }
                    if x == a {
                        return Some(y);
                    }
                }
                None
            }
            AND | OR => {
                for (v, other) in [(b, a), (a, b)] {
                    let (absorb, keep) = if op == AND { (OR, AND) } else { (AND, OR) };
                    if let Some((x, y)) = self.is_two(other, absorb)
                        && (x == v || y == v)
                    {
                        return Some(v);
                    }
                    if let Some((x, y)) = self.is_two(other, keep)
                        && (x == v || y == v)
                    {
                        return Some(other);
                    }
                }
                None
            }
            AND64 | OR64 => {
                for (v, other) in [(b, a), (a, b)] {
                    let (absorb, keep) = if op == AND64 {
                        (OR64, AND64)
                    } else {
                        (AND64, OR64)
                    };
                    if let Some((x, y)) = self.is_two(other, absorb)
                        && (x == v || y == v)
                    {
                        return Some(v);
                    }
                    if let Some((x, y)) = self.is_two(other, keep)
                        && (x == v || y == v)
                    {
                        return Some(other);
                    }
                }
                None
            }
            LT_U64 | LT_S64 => {
                if let Some(c) = self.g.constant(a) {
                    let next = if op == LT_S64 {
                        (c as i64).checked_add(1).map(|x| x as u64)
                    } else {
                        c.checked_add(1)
                    };
                    let Some(next) = next else {
                        return Some(self.number(I32, 0));
                    };
                    let k = self.number(I64, next);
                    let lt = self.two(op, b, k);
                    return Some(self.one(EQZ, lt));
                }
                let (ua, ub) = (self.is_one(a, WIDEN_U), self.is_one(b, WIDEN_U));
                if let (Some(x), Some(y)) = (ua, ub) {
                    return Some(self.two(LT_U, x, y));
                }
                let (sa, sb) = (self.is_one(a, WIDEN_S), self.is_one(b, WIDEN_S));
                if let (Some(x), Some(y)) = (sa, sb) {
                    return Some(self.two(LT_S, x, y));
                }
                None
            }
            LT_S | LT_U => {
                if op == LT_U && self.g.constant(a).is_some_and(|c| c as u32 == u32::MAX) {
                    return Some(self.number(I32, 0));
                }
                let ((la, ha), (lb, hb)) = (self.limits(a), self.limits(b));
                if op == LT_U && (la < 0 || lb < 0) {
                    return None;
                }
                if let Some(v) = self.decided(ha < lb, la >= hb) {
                    return Some(v);
                }
                // Both are not negative, so it is the same as the other comparison.
                if op == LT_U {
                    return Some(self.two(LT_S, a, b));
                }
                let (a, b) = (self.st.facts.find(a), self.st.facts.find(b));
                let (ba, da) = self.decompose_i32(a);
                let (bb, db) = self.decompose_i32(b);
                if ba == bb {
                    return Some(self.number(I32, u64::from(da < db)));
                }
                let less = self.st.facts.rel.get(&(a, b)).is_some_and(|&k| k <= -1);
                if less {
                    return Some(self.number(I32, 1));
                }
                let more = self.st.facts.rel.get(&(b, a)).is_some_and(|&k| k <= 0);
                if more {
                    return Some(self.number(I32, 0));
                }
                if ba != a || bb != b {
                    let less = self
                        .st
                        .facts
                        .rel
                        .get(&(ba, bb))
                        .is_some_and(|&k| k + da - db <= -1);
                    if less {
                        return Some(self.number(I32, 1));
                    }
                    let more = self
                        .st
                        .facts
                        .rel
                        .get(&(bb, ba))
                        .is_some_and(|&k| k + db - da <= 0);
                    if more {
                        return Some(self.number(I32, 0));
                    }
                }
                None
            }
            EQ64 => {
                if let (Some(ha), Some(hb)) = (self.high_bits(a, 8), self.high_bits(b, 8))
                    && ha != hb
                {
                    return Some(self.number(I32, 0));
                }
                self.same_words(a, b).or_else(|| self.same_words(b, a))
            }
            EQ => {
                let ((la, ha), (lb, hb)) = (self.limits(a), self.limits(b));
                (ha < lb || hb < la).then(|| self.number(I32, 0))
            }
            _ => None,
        }
    }
    /// `a == b` for 64 bits, when they are made of smaller things.
    fn same_words(&mut self, a: Id, b: Id) -> Option<Id> {
        // The builder's test for an overflow: a sum, and its lower half made wide again.
        if let Some(half) = self.is_one(a, WIDEN_S)
            && let Op::Two(wide @ (ADD64 | SUB64 | MUL64)) = self.g.node(b).op
            && let Op::Two(narrow @ (ADD | SUB | MUL)) = self.g.node(half).op
            && matches!((wide, narrow), (ADD64, ADD) | (SUB64, SUB) | (MUL64, MUL))
        {
            return self.no_overflow(half, narrow, b, wide);
        }
        // Two widened 32-bit values are equal exactly when their low halves are.
        let widen = |s: &Self, v: Id| s.is_one(v, WIDEN_S).or_else(|| s.is_one(v, WIDEN_U));
        if let (Some(x), Some(y)) = (widen(self, a), widen(self, b)) {
            return Some(self.two(EQ, x, y));
        }
        let ((x, s), (y, t)) = (self.is_two(a, OR64)?, self.is_two(b, OR64)?);
        let (x, y) = (self.is_one(x, WIDEN_U)?, self.is_one(y, WIDEN_U)?);
        let (s, t) = (self.g.constant(s)?, self.g.constant(t)?);
        if s >> 32 != t >> 32 {
            return Some(self.number(I32, 0));
        }
        if s as u32 != 0 || t as u32 != 0 {
            return None;
        }
        Some(self.two(EQ, x, y))
    }
    fn no_overflow(&mut self, half: Id, narrow: u8, sum: Id, wide: u8) -> Option<Id> {
        let (a, b) = self.is_two(half, narrow)?;
        let (x, y) = self.is_two(sum, wide)?;
        let narrow_of = |s: &Self, v: Id, want: Id| {
            s.is_one(v, WIDEN_S) == Some(want)
                || (s.g.constant(v).is_some()
                    && s.g.constant(v) == s.g.constant(want).map(|c| c as u32 as i32 as i64 as u64))
        };
        let straight = narrow_of(self, x, a) && narrow_of(self, y, b);
        let commutes = wide == ADD64 || wide == MUL64;
        if !straight && !(commutes && narrow_of(self, x, b) && narrow_of(self, y, a)) {
            return None;
        }
        let ((la, ha), (lb, hb)) = (self.limits(a), self.limits(b));
        if wide == MUL64 {
            let (a0, a1) = (i128::from(la), i128::from(ha));
            let (b0, b1) = (i128::from(lb), i128::from(hb));
            let ps = [a0 * b0, a0 * b1, a1 * b0, a1 * b1];
            let min_p = *ps.iter().min().unwrap();
            let max_p = *ps.iter().max().unwrap();
            if min_p >= i128::from(LEAST) && max_p <= i128::from(MOST) {
                return Some(self.number(I32, 1));
            }
            if min_p > i128::from(MOST) || max_p < i128::from(LEAST) {
                return Some(self.number(I32, 0));
            }
            return None;
        }
        let (low, high) = if wide == ADD64 {
            (la + lb, ha + hb)
        } else {
            (la - hb, ha - lb)
        };
        if low >= LEAST && high <= MOST {
            return Some(self.number(I32, 1));
        }
        if low > MOST || high < LEAST {
            return Some(self.number(I32, 0));
        }
        // With a constant, one comparison tells whether the other operand is near the end.
        let c = i64::from(self.g.constant(b)? as u32 as i32);
        let c = if wide == ADD64 { c } else { -c };
        if c >= 0 {
            let end = self.number(I32, u64::from((MOST - c) as u32));
            let over = self.two(LT_S, end, a);
            Some(self.one(EQZ, over))
        } else {
            let end = self.number(I32, u64::from((LEAST - c) as i32 as u32));
            let under = self.two(LT_S, a, end);
            Some(self.one(EQZ, under))
        }
    }
    /// The smallest and the largest value of an integer, seen as signed.
    pub(super) fn limits(&mut self, v: Id) -> (i64, i64) {
        let (mut low, mut high) = self.limits_of(v, 4);
        if let Some(&(l, h)) = self.st.facts.limits.get(&v) {
            (low, high) = (low.max(l), high.min(h));
        }
        (low, high)
    }
    fn limits_of(&mut self, v: Id, depth: u32) -> (i64, i64) {
        let all = (LEAST, MOST);
        let n = *self.g.node(v);
        let of = |s: &mut Self, v: Id| {
            let v = s.st.facts.find(v);
            let (mut low, mut high) = s.limits_of(v, depth - 1);
            if let Some(&(l, h)) = s.st.facts.limits.get(&v) {
                (low, high) = (low.max(l), high.min(h));
            }
            (low, high)
        };
        if n.op == Op::Const {
            let c = i64::from(n.imm as u32 as i32);
            return (c, c);
        }
        if depth == 0 {
            return all;
        }
        let args = self.g.args(v).to_vec();
        match n.op {
            Op::Load(0x2C) => (-128, 127),
            Op::Load(0x2D) => (0, 255),
            Op::Load(0x2E) => (-32768, 32767),
            Op::Load(0x2F) => (0, 65535),
            Op::Load(0x28) => self.loaded_limits(args[0], n.imm, false),
            Op::One(WRAP) if self.g.node(args[0]).op == Op::Load(0x29) => {
                let inner = *self.g.node(args[0]);
                let address = self.g.args(args[0])[0];
                self.loaded_limits(address, inner.imm, true)
            }
            Op::One(op) if op == EQZ || op == 0x50 => (0, 1),
            Op::Two(0x46..=0x4F | 0x51..=0x5A | 0x61..=0x66) => (0, 1),
            Op::Two(AND) => {
                let (a, b) = (of(self, args[0]), of(self, args[1]));
                match (a.0 >= 0, b.0 >= 0) {
                    (true, true) => (0, a.1.min(b.1)),
                    (true, false) => (0, a.1),
                    (false, true) => (0, b.1),
                    _ => all,
                }
            }
            Op::Two(OR | XOR) => {
                let (a, b) = (of(self, args[0]), of(self, args[1]));
                if a.0 >= 0 && b.0 >= 0 {
                    let m = (a.1 as u32) | (b.1 as u32);
                    let hi = if m == 0 {
                        0
                    } else {
                        u32::MAX >> m.leading_zeros()
                    };
                    (0, i64::from(hi))
                } else {
                    all
                }
            }
            Op::Two(SHR_U) => match self.g.constant(args[1]) {
                Some(c) if c & 31 != 0 => {
                    let s = (c & 31) as u32;
                    let (lo, hi) = of(self, args[0]);
                    if lo >= 0 && lo <= hi {
                        (lo >> s, hi >> s)
                    } else {
                        (0, (1 << (32 - s)) - 1)
                    }
                }
                Some(_) => of(self, args[0]),
                _ => all,
            },
            Op::Two(0x75) => {
                let Some(c) = self.g.constant(args[1]) else {
                    return all;
                };
                let s = (c & 31) as u32;
                let (lo, hi) = of(self, args[0]);
                (lo >> s, hi >> s)
            }
            Op::Two(op @ (ADD | SUB)) => {
                let (a, b) = (of(self, args[0]), of(self, args[1]));
                let (low, high) = if op == ADD {
                    (a.0 + b.0, a.1 + b.1)
                } else {
                    (a.0 - b.1, a.1 - b.0)
                };
                if low >= LEAST && high <= MOST {
                    (low, high)
                } else {
                    all
                }
            }
            Op::Two(MUL) => {
                let (a, b) = (of(self, args[0]), of(self, args[1]));
                let (a0, a1) = (i128::from(a.0), i128::from(a.1));
                let (b0, b1) = (i128::from(b.0), i128::from(b.1));
                let ps = [a0 * b0, a0 * b1, a1 * b0, a1 * b1];
                let (lo, hi) = (*ps.iter().min().unwrap(), *ps.iter().max().unwrap());
                if lo >= i128::from(LEAST) && hi <= i128::from(MOST) {
                    (lo as i64, hi as i64)
                } else {
                    all
                }
            }
            Op::Two(SHL) => match self.g.constant(args[1]) {
                Some(c) => {
                    let s = (c & 31) as u32;
                    let (a, b) = of(self, args[0]);
                    if s == 0 {
                        (a, b)
                    } else {
                        let (lo, hi) = (i128::from(a) << s, i128::from(b) << s);
                        if lo >= i128::from(LEAST) && hi <= i128::from(MOST) {
                            (lo as i64, hi as i64)
                        } else {
                            all
                        }
                    }
                }
                None => all,
            },
            Op::Two(0x70) => {
                let c = self.g.constant(args[1]).map_or(0, |c| c as u32);
                if c > 0 && c <= i32::MAX as u32 {
                    (0, i64::from(c - 1))
                } else {
                    all
                }
            }
            Op::Two(0x6F) => {
                let m = self
                    .g
                    .constant(args[1])
                    .map(|c| i64::from((c as u32 as i32).unsigned_abs()));
                match m {
                    Some(m) if m > 0 => {
                        let (lo, hi) = of(self, args[0]);
                        if lo >= 0 {
                            (0, (m - 1).min(hi))
                        } else if hi <= 0 {
                            ((-(m - 1)).max(lo), 0)
                        } else {
                            (-(m - 1), m - 1)
                        }
                    }
                    _ => all,
                }
            }
            Op::Phi if !self.open.contains(&v) && args.len() <= 4 => {
                let all = args.iter().map(|&a| of(self, a));
                all.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
                    .unwrap_or((LEAST, MOST))
            }
            Op::Select => {
                let (a, b) = (of(self, args[0]), of(self, args[1]));
                (a.0.min(b.0), a.1.max(b.1))
            }
            _ => all,
        }
    }

    /// Limits of an integer that a load gives, or of the low half of a 64-bit load.
    fn loaded_limits(&mut self, address: Id, offset: u64, wide: bool) -> (i64, i64) {
        let at = self
            .world
            .place(&self.g, &mut self.pointers, address, offset);
        // Elements have eight bytes each, so there cannot be more.
        if at.kind == Kind::Record && at.offset == self.world.length {
            (0, 1 << 29)
        } else if !wide
            && ((at.kind == Kind::Typed && at.offset == self.world.abs.ta_length)
                || (at.kind == Kind::String
                    && (at.offset == self.world.abs.string_len
                        || at.offset == self.world.abs.string_view_len)))
        {
            (0, MOST)
        } else {
            (LEAST, MOST)
        }
    }
    /// Splits `v` into `x + k` or `x - k` when no signed wrap can happen.
    fn decompose_i32(&mut self, v: Id) -> (Id, i64) {
        let v = self.st.facts.find(v);
        if let Some((x, k)) = self.is_two(v, ADD)
            && let Some(c) = self.g.constant(k)
        {
            let c = i64::from(c as u32 as i32);
            let (lx, hx) = self.limits(x);
            if lx + c >= LEAST && hx + c <= MOST {
                return (x, c);
            }
        }
        if let Some((x, k)) = self.is_two(v, SUB)
            && let Some(c) = self.g.constant(k)
        {
            let c = i64::from(c as u32 as i32);
            let (lx, hx) = self.limits(x);
            if lx - c >= LEAST && hx - c <= MOST {
                return (x, -c);
            }
        }
        (v, 0)
    }
    /// The high 32 bits of a 64-bit value, when they are known exactly.
    fn high_bits(&self, v: Id, depth: u32) -> Option<u64> {
        if depth == 0 {
            return None;
        }
        let v = self.st.facts.find(v);
        let n = *self.g.node(v);
        match n.op {
            Op::Const => (n.ty == I64).then_some(n.imm >> 32),
            Op::One(WIDEN_U) => Some(0),
            Op::Two(OR64) => {
                let (x, y) = self.is_two(v, OR64)?;
                let x = self.high_bits(x, depth - 1)?;
                Some(x | self.high_bits(y, depth - 1)?)
            }
            Op::Two(XOR64) => {
                let (x, y) = self.is_two(v, XOR64)?;
                let x = self.high_bits(x, depth - 1)?;
                Some(x ^ self.high_bits(y, depth - 1)?)
            }
            Op::Two(AND64) => {
                let (x, y) = self.is_two(v, AND64)?;
                let (hx, hy) = (self.high_bits(x, depth - 1), self.high_bits(y, depth - 1));
                match (hx, hy) {
                    (Some(a), Some(b)) => Some(a & b),
                    (Some(0), _) | (_, Some(0)) => Some(0),
                    _ => None,
                }
            }
            Op::Two(SHR_U64) => {
                let (_, k) = self.is_two(v, SHR_U64)?;
                ((self.g.constant(k)? & 63) >= 32).then_some(0)
            }
            _ => None,
        }
    }
    /// The largest unsigned value a 32-bit integer can have here.
    fn unsigned_high(&mut self, v: Id) -> u32 {
        let (lo, hi) = self.limits(v);
        if lo > hi {
            u32::MAX
        } else if lo >= 0 {
            hi as u32
        } else if hi < 0 {
            hi as i32 as u32
        } else {
            u32::MAX
        }
    }

    // ------------------------------------------------------------ what a branch proves
    pub(super) fn learn(&mut self, c: Id, truth: bool) {
        let c = self.st.facts.find(c);
        let n = *self.g.node(c);
        let args: Vec<Id> = self
            .g
            .args(c)
            .iter()
            .map(|&a| self.st.facts.find(a))
            .collect();
        match n.op {
            Op::Const => return,
            Op::One(EQZ) => self.learn(args[0], !truth),
            Op::One(0x50) if truth => {
                let zero = self.number(I64, 0);
                self.equal(args[0], zero);
            }
            Op::Two(EQ | EQ64) if truth => self.equal(args[0], args[1]),
            Op::Two(NE | NE64) if !truth => self.equal(args[0], args[1]),
            Op::Two(EQ | NE) => {
                let known = match (self.g.constant(args[0]), self.g.constant(args[1])) {
                    (Some(c), None) => Some((args[1], c)),
                    (None, Some(c)) => Some((args[0], c)),
                    _ => None,
                };
                if let Some((v, c)) = known
                    && let Some(set) = self.st.facts.among.get_mut(&v)
                {
                    set.retain(|x| *x != c);
                    if let [only] = set[..] {
                        let only = self.number(I32, only);
                        self.equal(v, only);
                    }
                }
            }
            Op::Two(LT_S) => self.learn_lt(args[0], args[1], truth),
            Op::Two(GE_S) => self.learn_lt(args[0], args[1], !truth),
            Op::Two(0x4A) => self.learn_lt(args[1], args[0], truth),
            Op::Two(0x4C) => self.learn_lt(args[1], args[0], !truth),
            Op::Two(LT_U) => self.learn_lt_u(args[0], args[1], truth),
            Op::Two(GE_U) => self.learn_lt_u(args[0], args[1], !truth),
            Op::Two(0x4B) => self.learn_lt_u(args[1], args[0], truth),
            Op::Two(0x4D) => self.learn_lt_u(args[1], args[0], !truth),
            Op::Two(AND) if truth && args.iter().all(|&a| self.is_truth(a)) => {
                args.iter().for_each(|&a| self.learn(a, true));
            }
            Op::Two(OR) if !truth => args.iter().for_each(|&a| self.learn(a, false)),
            Op::Two(OR) => {
                if let Some((v, set)) = self.alternatives(c) {
                    let known = self.st.facts.among.get(&v);
                    let set: Vec<u64> = match known {
                        Some(old) => set.into_iter().filter(|x| old.contains(x)).collect(),
                        None => set,
                    };
                    if let [only] = set[..] {
                        let only = self.number(I32, only);
                        self.equal(v, only);
                    } else {
                        self.st.facts.among.insert(v, set);
                    }
                }
            }
            _ => {}
        }
        if truth && !self.is_truth(c) {
            let (lo, hi) = self.limits(c);
            if lo < 0 || hi > 1 {
                return;
            }
        }
        let c = self.st.facts.find(c);
        if self.g.constant(c).is_none() {
            let truth = self.number(I32, truth.into());
            self.st.facts.is.insert(c, truth);
        }
    }
    /// Learns from `a < b`, or from its opposite when `truth` is false.
    fn learn_lt(&mut self, a: Id, b: Id, truth: bool) {
        let ((la, ha), (lb, hb)) = (self.limits(a), self.limits(b));
        let f = &mut self.st.facts;
        if truth {
            f.limit(a, la, hb - 1);
            f.limit(b, la + 1, hb);
        } else {
            f.limit(a, lb, ha);
            f.limit(b, lb, ha);
        }
        if self.g.node(a).ty == I32 && self.g.node(b).ty == I32 {
            if truth {
                self.st.facts.record_rel(a, b, -1);
            } else {
                self.st.facts.record_rel(b, a, 0);
            }
            let (ba, da) = self.decompose_i32(a);
            let (bb, db) = self.decompose_i32(b);
            if ba != a || bb != b {
                if truth {
                    self.st.facts.record_rel(ba, bb, -1 + db - da);
                } else {
                    self.st.facts.record_rel(bb, ba, da - db);
                }
            }
        }
    }
    /// Learns from `a < b` without a sign, or from its opposite when `truth` is false.
    fn learn_lt_u(&mut self, a: Id, b: Id, truth: bool) {
        if truth {
            let (low, high) = self.limits(b);
            if low >= 0 {
                self.st.facts.limit(a, 0, high - 1);
            }
        }
    }
    /// The value that a true condition compares with constants, and these.
    fn alternatives(&self, c: Id) -> Option<(Id, Vec<u64>)> {
        if let Some((a, b)) = self.is_two(c, EQ) {
            return Some((a, vec![self.g.constant(b)?]));
        }
        if let Some((a, b)) = self.is_two(c, AND) {
            return self.alternatives(a).or_else(|| self.alternatives(b));
        }
        let (a, b) = self.is_two(c, OR)?;
        let ((x, mut all), (y, more)) = (self.alternatives(a)?, self.alternatives(b)?);
        all.extend(more);
        all.sort_unstable();
        all.dedup();
        (x == y).then_some((x, all))
    }
    /// Two values turned out to be the same.
    fn equal(&mut self, a: Id, b: Id) {
        let (a, b) = (self.st.facts.find(a), self.st.facts.find(b));
        if a == b {
            return;
        }
        let constant = |v: Id| self.g.constant(v).is_some();
        let (from, to) = match (constant(a), constant(b)) {
            (true, true) => return,
            (true, false) => (b, a),
            (false, true) => (a, b),
            (false, false) => (a.max(b), a.min(b)),
        };
        self.st.facts.is.insert(from, to);
    }

    // ------------------------------------------------------------ memory
    fn at(&mut self, address: Id, offset: u64) -> Place {
        self.world
            .place(&self.g, &mut self.pointers, address, offset)
    }
    pub(super) fn load(&mut self, op: Op, ty: u8, address: Id, offset: u64) -> Id {
        // A half that becomes wide is a load of the half.
        if op == Op::Load(0x35) {
            let v = self.load(Op::Load(0x28), I32, address, offset);
            return self.one(WIDEN_U, v);
        }
        let mut at = self.at(address, offset);
        at.base = if at.base == NONE {
            NONE
        } else {
            self.st.facts.find(at.base)
        };
        if at.kind == Kind::Cell && (FLAGS..FLAGS + 4).contains(&at.offset) {
            return self.load_flags(op, ty, address, offset, at);
        }
        let width = op.width();
        if let Some(v) = self.remembered(at, op, ty) {
            return v;
        }
        let v = self.place(op, ty, offset, &[address]);
        if matches!(op, Op::Load(0x28 | 0x29 | 0x2A | 0x2B | 0x2D))
            && !matches!(at.kind, Kind::CellSlot | Kind::OverDyn)
        {
            self.st.memory.insert(at, (v, width));
        }
        v
    }
    /// What memory is known to hold there.
    fn remembered(&mut self, at: Place, op: Op, ty: u8) -> Option<Id> {
        let find = |s: &Self, v: Id| s.st.facts.find(v);
        if let Some(&(v, w)) = self.st.memory.get(&at)
            && w == op.width()
            && self.g.node(v).ty == ty
        {
            return Some(find(self, v));
        }
        if op != Op::Load(0x28) {
            return None;
        }
        // Half of a word.
        if let Some(&(v, 8)) = self.st.memory.get(&at)
            && self.g.node(v).ty == I64
        {
            let v = find(self, v);
            return Some(self.one(WRAP, v));
        }
        let before = Place {
            offset: at.offset.wrapping_sub(4),
            ..at
        };
        if at.offset >= 4
            && let Some(&(v, 8)) = self.st.memory.get(&before)
            && self.g.node(v).ty == I64
        {
            let (v, by) = (find(self, v), self.number(I64, 32));
            let high = self.two(SHR_U64, v, by);
            return Some(self.one(WRAP, high));
        }
        None
    }
    /// The flags of an object, or one byte of them. Some of the bits can change at any time, so
    /// loads are remembered with those that can have since.
    fn load_flags(&mut self, op: Op, ty: u8, address: Id, offset: u64, at: Place) -> Id {
        let part = at.offset - FLAGS;
        if op != Op::Load(0x28) && op != Op::Load(0x2D) {
            return self.place(op, ty, offset, &[address]);
        }
        let list = self.st.flags.entry(at.base).or_default();
        let word = match list.iter().find(|x| x.1 == 0) {
            Some(x) => x.0,
            None => {
                let older = list.clone();
                let start = offset - u64::from(part);
                let v = self.place(Op::Load(0x28), I32, start, &[address]);
                if !older.is_empty() {
                    self.similar.insert(v, older);
                }
                self.st.flags.entry(at.base).or_default().push((v, 0));
                v
            }
        };
        if op == Op::Load(0x28) {
            return word;
        }
        let mask = self.number(I32, 255 << (8 * part));
        let bits = self.two(AND, word, mask);
        let by = self.number(I32, u64::from(8 * part));
        self.two(SHR_U, bits, by)
    }
    pub(super) fn store(&mut self, op: Op, address: Id, value: Id, offset: u64) {
        let mut at = self.at(address, offset);
        if at.base != NONE {
            at.base = self.st.facts.find(at.base);
        }
        let width = op.width();
        let mut st = std::mem::take(&mut self.st);
        st.stored(at, width, |s, a, b| self.distinct(s, a, b));
        self.st = st;
        self.place(op, 0, offset, &[address, value]);
        if at.kind == Kind::Cell && at.offset == FLAGS && op == Op::Store(0x37) {
            let flags = self.one(WRAP, value);
            self.st.flags.insert(at.base, vec![(flags, 0)]);
        } else if matches!(op, Op::Store(0x36..=0x39))
            && !matches!(at.kind, Kind::Other | Kind::CellSlot | Kind::OverDyn)
        {
            self.st.memory.insert(at, (value, width));
        }
    }
    /// Whether two objects are not the same one for sure, because their shapes differ.
    fn distinct(&self, st: &State, a: Id, b: Id) -> bool {
        let (a, b) = (st.facts.find(a), st.facts.find(b));
        if a == b {
            return false;
        }
        let (x, y) = (self.shapes(st, a), self.shapes(st, b));
        match (x, y) {
            (Some(x), Some(y)) => !x.iter().any(|s| y.contains(s)),
            _ => false,
        }
    }
    /// The shapes that an object can have now.
    fn shapes(&self, st: &State, object: Id) -> Option<Vec<u64>> {
        let at = Place {
            kind: Kind::Cell,
            offset: SHAPE,
            base: object,
        };
        let &(v, width) = st.memory.get(&at)?;
        let v = st.facts.find(v);
        let half = if width == 4 {
            v
        } else {
            let key = (Op::One(WRAP), I32, 0, [v, NONE, NONE]);
            match self.g.constant(v) {
                Some(c) => return Some(vec![c & 0xFFFF_FFFF]),
                None => st.facts.find(*self.cse.get(&key)?),
            }
        };
        match self.g.constant(half) {
            Some(c) => Some(vec![c]),
            None => st.facts.among.get(&half).cloned(),
        }
    }
    pub(super) fn call(&mut self, f: u32, ty: u8, args: &[Id]) -> Id {
        let v = self.place(Op::Call(f), ty, 0, args);
        let first = args.first().and_then(|&a| self.g.constant(a));
        let ways = args.get(1).and_then(|&a| self.g.constant(a)).unwrap_or(4) as u32 & 255;
        for &effect in effects(f) {
            self.st.called(self.world, effect, first, ways);
        }
        v
    }
    pub(super) fn question(question: u64, about: Id) -> Place {
        Place {
            kind: if question as u32 & super::ABOUT_ARRAY == 0 {
                Kind::Noted
            } else {
                Kind::Listed
            },
            offset: question as u32,
            base: about,
        }
    }
    /// Whether the builder noted an answer, or the answer.
    pub(super) fn noted(&mut self, op: Op, ty: u8, question: u64, about: Id) -> Id {
        let answer = self.st.memory.get(&Self::question(question, about));
        let answer = answer.map(|x| self.st.facts.find(x.0));
        match (op, answer) {
            (Op::Known, answer) => self.number(I32, answer.is_some().into()),
            (_, Some(v)) => v,
            // Only code that nothing reaches asks for an answer that is not there.
            _ => self.number(ty, 0),
        }
    }
}
