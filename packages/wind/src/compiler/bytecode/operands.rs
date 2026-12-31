// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Second words that say how an instruction uses its operands. The compiler builds them and the
//! interpreter reads them, so both sides share one definition of every bit.

use super::Opcode;
use crate::tuning;
use crate::value::TAG_INT32;

/// How `CmpJmp` and `CmpImmJmp` compare their operands. The last four compare what `>>> 0` makes
/// of both operands, which asm.js code does for every unsigned number.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CompareTest {
    StrictEq = 0,
    LooseEq = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
    Below = 6,
    BelowOrEqual = 7,
    Above = 8,
    AboveOrEqual = 9,
    SameType = 10,
}

/// Set in the second word of a compare-and-jump instruction that jumps on a true result.
/// The distance fills the low 24 bits, and the test is between the two.
pub(crate) const JUMP_WHEN_TRUE: u32 = 1 << 31;

impl CompareTest {
    /// Reads the comparison from the second word of an instruction.
    /// An unknown one is an error that `verify_chunk` reports.
    #[inline(always)]
    pub(crate) const fn from_payload(payload: u32) -> Option<Self> {
        Some(match (payload >> 24) & 0x7F {
            0 => Self::StrictEq,
            1 => Self::LooseEq,
            2 => Self::Lt,
            3 => Self::Le,
            4 => Self::Gt,
            5 => Self::Ge,
            6 if tuning::COMPARISONS => Self::Below,
            7 if tuning::COMPARISONS => Self::BelowOrEqual,
            8 if tuning::COMPARISONS => Self::Above,
            9 if tuning::COMPARISONS => Self::AboveOrEqual,
            10 if tuning::COMPARISONS => Self::SameType,
            _ => return None,
        })
    }

    /// The second word of an instruction that jumps when the result is `when`.
    /// The distance is added once the jump is resolved.
    pub(crate) const fn payload(self, when: bool) -> u32 {
        ((self as u32) << 24) | if when { JUMP_WHEN_TRUE } else { 0 }
    }

    /// The same comparison of two operands that `>>> 0` was applied to.
    /// Equality has none, because asm.js code compares signed numbers there.
    pub(crate) const fn unsigned(self) -> Option<Self> {
        Some(match self {
            Self::Lt => Self::Below,
            Self::Le => Self::BelowOrEqual,
            Self::Gt => Self::Above,
            Self::Ge => Self::AboveOrEqual,
            _ => return None,
        })
    }
}

/// How `GetElemAt` and `SetElemAt` get the index: key plus offset, shifted right. Then the key
/// takes a step. An offset, shift or step of 0 does nothing, so no form needs a branch.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct ElemIndex(u32);

impl ElemIndex {
    const SHIFT: u32 = 16;
    const STEP: u32 = 21;
    const SUBTRACTS: u32 = 1 << 23;
    const TO_INT: u32 = 1 << 24;
    const VALUE_TO_INT: u32 = 25;

    #[inline(always)]
    pub(crate) const fn from_word(word: u32) -> Self {
        Self(word)
    }

    pub(crate) const fn word(self) -> u32 {
        self.0
    }

    const fn with_offset(offset: i16) -> Self {
        Self(offset as u16 as u32)
    }

    pub(crate) const fn plus(offset: i16) -> Self {
        Self::with_offset(offset)
    }

    /// `key - offset` is not `key + -offset` when the key is a string.
    /// Integers do not care, so the constant is stored ready to be added.
    pub(crate) const fn minus(offset: i16) -> Self {
        Self(Self::with_offset(-offset).0 | Self::SUBTRACTS)
    }

    /// The key of `a[++i]` or `a[i++]`. The index is taken before the step, so the first form
    /// has the step as its offset as well.
    pub(crate) const fn step(by: i8, postfix: bool) -> Self {
        let offset = if postfix { 0 } else { by as i16 };
        Self(Self::with_offset(offset).0 | ((by as u32 & 3) << Self::STEP))
    }

    pub(crate) const fn shifted(self, by: u8) -> Self {
        Self(self.0 | ((by as u32 & 31) << Self::SHIFT))
    }

    pub(crate) const fn cut_to_int(self) -> Self {
        Self(self.0 | Self::TO_INT)
    }

    /// The element itself is read as `a[i] | 0`.
    /// See `least_bits` for what that costs.
    pub(crate) const fn cut_value_to_int(self) -> Self {
        Self(self.0 | (1 << Self::VALUE_TO_INT))
    }

    #[inline(always)]
    pub(crate) const fn offset(self) -> i32 {
        self.0 as u16 as i16 as i32
    }

    #[inline(always)]
    pub(crate) const fn shift(self) -> u32 {
        (self.0 >> Self::SHIFT) & 31
    }

    /// What is added to the key afterwards: -1, 0 or 1.
    /// The field has two bits, and the upper one is the sign.
    #[inline(always)]
    pub(crate) const fn step_by(self) -> i32 {
        ((self.0 << (30 - Self::STEP)) as i32) >> 30
    }

    /// Returns the non-negative element index for a key inside `small_int`'s range.
    /// Negative shifted results return `None` so the general path handles them.
    #[inline(always)]
    pub(crate) const fn index_u32(self, key: i32) -> Option<u32> {
        let index = (key + self.offset()) >> self.shift();
        if index >= 0 { Some(index as u32) } else { None }
    }

    /// An element with fewer bits than this needs a conversion. Integers have the largest tag, so
    /// one comparison serves both `a[i]`, where nothing is too small, and `a[i] | 0`.
    #[inline(always)]
    pub(crate) const fn least_bits(self) -> u64 {
        let wants_int = (self.0 >> Self::VALUE_TO_INT) & 1;
        (wants_int as u64).wrapping_neg() & TAG_INT32
    }

    pub(crate) const fn steps(self) -> bool {
        self.step_by() != 0
    }

    pub(crate) const fn subtracts(self) -> bool {
        self.0 & Self::SUBTRACTS != 0
    }

    pub(crate) const fn to_int(self) -> bool {
        self.0 & Self::TO_INT != 0
    }

    pub(crate) const fn value_to_int(self) -> bool {
        self.least_bits() != 0
    }
}

/// What `AddWrap` adds to the left operand: the register, the low 16 bits, or neither negated by
/// a branch. The top bits count the high bits that a mask such as `& 255` clears in the sum.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct WrapOperand(u32);

impl WrapOperand {
    const REGISTER: u32 = 16;
    const SUBTRACTS: u32 = 17;
    const CLEARED: u32 = 24;

    #[inline(always)]
    pub(crate) const fn from_word(word: u32) -> Self {
        Self(word)
    }

    pub(crate) const fn word(self) -> u32 {
        self.0
    }

    /// The right operand is register `c` of the instruction.
    /// See `with_constant` for the other form.
    pub(crate) const fn new(subtracts: bool, cleared: u32) -> Self {
        let sign = (subtracts as u32) << Self::SUBTRACTS;
        Self((1 << Self::REGISTER) | sign | ((cleared & 31) << Self::CLEARED))
    }

    /// Replaces the register by a constant, which may not be `i16::MIN`. It is stored ready to be
    /// added, and register `c` has to repeat the left operand, because its type is checked.
    pub(crate) const fn with_constant(self, constant: i16) -> Self {
        let ready = if self.subtracts() {
            -constant
        } else {
            constant
        };
        Self((self.0 & !(1 << Self::REGISTER)) | ready as u16 as u32)
    }

    /// All bits of the result are the flag at `bit`.
    /// That turns a choice between two operands into arithmetic.
    #[inline(always)]
    const fn spread(self, bit: u32) -> i32 {
        ((self.0 << (31 - bit)) as i32) >> 31
    }

    /// Adds or subtracts the operands as wrapping 32-bit integers without applying the mask.
    /// Shared so `fast_add_wrap` applies `cut` and stores the result in a single epilogue.
    #[inline(always)]
    pub(crate) const fn raw_sum(self, left: i32, right: i32) -> i32 {
        let sign = self.spread(Self::SUBTRACTS);
        let right = ((right & self.spread(Self::REGISTER)) ^ sign).wrapping_sub(sign);
        let constant = self.0 as u16 as i16 as i32;
        left.wrapping_add(right).wrapping_add(constant)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) const fn sum(self, left: i32, right: i32) -> i32 {
        self.cut(self.raw_sum(left, right))
    }

    /// Returns the signed constant already negated for subtraction, or `None` for a register.
    /// Adding `f64::from(ready)` handles both `+` and `-` constants without a sign branch.
    #[inline(always)]
    pub(crate) const fn ready_constant(self) -> Option<i16> {
        if self.0 & (1 << Self::REGISTER) != 0 {
            return None;
        }
        Some(self.0 as u16 as i16)
    }

    /// Returns bit 63 when this instruction subtracts a register operand, or 0 otherwise.
    /// XORing with an `f64`'s bits negates the right operand without branching or pool loads.
    #[inline(always)]
    pub(crate) const fn sign_bit_mask(self) -> u64 {
        ((self.0 & (1 << Self::SUBTRACTS)) as u64) << (63 - Self::SUBTRACTS)
    }

    /// The constant as the source has it, or `None` when the right operand is a register.
    /// Only operands that are not integers need to know.
    pub(crate) const fn constant(self) -> Option<i32> {
        if self.0 & (1 << Self::REGISTER) != 0 {
            return None;
        }
        let ready = self.0 as u16 as i16 as i32;
        Some(if self.subtracts() { -ready } else { ready })
    }

    pub(crate) const fn subtracts(self) -> bool {
        self.0 & (1 << Self::SUBTRACTS) != 0
    }

    #[inline(always)]
    const fn mask(self) -> u32 {
        u32::MAX >> ((self.0 >> Self::CLEARED) & 31)
    }

    #[inline(always)]
    pub(crate) const fn cut(self, sum: i32) -> i32 {
        ((sum as u32) & self.mask()) as i32
    }

    /// The operator and constant that cut the sum in the source.
    /// Operands that are not numbers go through both steps one by one.
    pub(crate) const fn cutter(self) -> (Opcode, i32) {
        match self.mask() {
            u32::MAX => (Opcode::BitOr, 0),
            mask => (Opcode::BitAnd, mask as i32),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CompareTest, ElemIndex, JUMP_WHEN_TRUE, WrapOperand};
    use crate::tuning;
    use crate::value::Value;

    #[test]
    fn indices_keep_every_part_apart() {
        let index = ElemIndex::minus(32_767).shifted(31).cut_value_to_int();
        assert_eq!((index.offset(), index.shift()), (-32_767, 31));
        assert_eq!(index.step_by(), 0);
        assert!(index.subtracts() && index.value_to_int() && !index.to_int());
        assert_eq!(ElemIndex::from_word(index.word()), index);
        for by in [-1, 1] {
            let (prefix, postfix) = (ElemIndex::step(by, false), ElemIndex::step(by, true));
            let by = i32::from(by);
            assert_eq!((prefix.offset(), prefix.step_by()), (by, by));
            assert_eq!((postfix.offset(), postfix.step_by()), (0, by));
            assert!(!prefix.subtracts() && !postfix.value_to_int() && !prefix.to_int());
            assert_eq!(prefix.index_u32(5), Some((5 + by) as u32));
            assert_eq!(postfix.index_u32(5), Some(5));
        }
        let shifted = ElemIndex::plus(8).shifted(2).cut_to_int();
        assert_eq!(shifted.index_u32(5), Some(3));
        assert_eq!(ElemIndex::minus(10).index_u32(5), None);
        assert_eq!((shifted.step_by(), shifted.to_int()), (0, true));
    }

    #[test]
    fn only_integers_reach_the_bits_that_a_cut_element_needs() {
        let (plain, cut) = (ElemIndex::plus(1), ElemIndex::default().cut_value_to_int());
        assert_eq!(plain.least_bits(), 0);
        for int in [0, -1, i32::MIN, i32::MAX] {
            assert!(Value::from_i32(int).to_bits() >= cut.least_bits());
        }
        for other in [Value::from_f64(1.5), Value::from_f64(-1e300), Value::TRUE] {
            assert!(other.to_bits() < cut.least_bits());
        }
        assert!(Value::UNDEFINED.to_bits() < cut.least_bits());
    }

    #[test]
    fn sums_are_cut_as_their_mask_says() {
        let byte = WrapOperand::new(true, 24).with_constant(-3);
        assert_eq!((byte.constant(), byte.subtracts()), (Some(-3), true));
        // The register repeats the left operand and must not count.
        assert_eq!((byte.sum(-4, -4), byte.sum(253, 253)), (255, 0));
        assert_eq!(byte.cutter().1, 255);
        let (add, subtract) = (WrapOperand::new(false, 0), WrapOperand::new(true, 0));
        assert_eq!((add.constant(), add.cutter().1), (None, 0));
        assert_eq!(add.sum(i32::MAX, 1), i32::MIN);
        assert_eq!(subtract.sum(i32::MIN, 1), i32::MAX);
        assert_eq!(subtract.sum(0, i32::MIN), i32::MIN);
        assert_eq!(add.with_constant(32_767).sum(-1, -1), 32_766);
        assert_eq!(WrapOperand::new(false, 1).sum(-1, 0), i32::MAX);
    }

    #[test]
    fn every_test_survives_its_payload() {
        let tests = if tuning::COMPARISONS { 11 } else { 6 };
        for raw in 0..tests {
            let test = CompareTest::from_payload(raw << 24).expect("known test");
            assert_eq!(CompareTest::from_payload(test.payload(true)), Some(test));
            assert_eq!(test.payload(true) & !JUMP_WHEN_TRUE, test.payload(false));
        }
        assert_eq!(CompareTest::from_payload(tests << 24), None);
    }
}
