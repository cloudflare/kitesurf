// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared operand encoding and decoding layouts for 32-bit instruction words.
//! Both vm/dispatch.rs and the Kani proof harnesses decode operands through this module.

use super::{BINARY_CONST_LEFT, BinaryConstOp, Opcode};

/// Encodes `[op:8][a:8][b:8][c:8]`.
#[inline]
pub const fn encode_abc(op: Opcode, a: u8, b: u8, c: u8) -> u32 {
    (op as u32) | ((a as u32) << 8) | ((b as u32) << 16) | ((c as u32) << 24)
}

/// Encodes `[op:8][a:8][bx:16]`.
#[inline]
pub const fn encode_abx(op: Opcode, a: u8, bx: u16) -> u32 {
    (op as u32) | ((a as u32) << 8) | ((bx as u32) << 16)
}

/// Encodes `[op:8][a:8][b:8][imm:i8]`.
#[inline]
pub const fn encode_abci(op: Opcode, a: u8, b: u8, imm: i8) -> u32 {
    encode_abc(op, a, b, imm as u8)
}

/// Encodes `[op:8][sjx:i24]` signed relative jump.
#[inline]
pub const fn encode_sjx(op: Opcode, delta: i32) -> u32 {
    (op as u32) | (((delta as u32) & 0x00FF_FFFF) << 8)
}

/// Decodes opcode byte from instruction word.
#[inline]
pub const fn decode_op(word: u32) -> Opcode {
    Opcode::from_u8(word as u8)
}

/// Decodes operand `a` (`u8`).
#[inline]
pub const fn decode_a(word: u32) -> u8 {
    (word >> 8) as u8
}

/// Decodes operand `b` (`u8`).
#[inline]
pub const fn decode_b(word: u32) -> u8 {
    (word >> 16) as u8
}

/// Decodes operand `c` (`u8`).
#[inline]
pub const fn decode_c(word: u32) -> u8 {
    (word >> 24) as u8
}

/// Decodes operand `imm` (`i8`) from `ABCi`.
#[inline]
pub const fn decode_imm8(word: u32) -> i8 {
    (word >> 24) as u8 as i8
}

/// Decodes operand `bx` (`u16`) from `ABx`.
#[inline]
pub const fn decode_bx(word: u32) -> u16 {
    (word >> 16) as u16
}

/// Decodes signed 16-bit operand `sbx` from `ABx`.
#[inline]
pub const fn decode_sbx(word: u32) -> i16 {
    (word >> 16) as u16 as i16
}

/// Decodes signed 24-bit jump delta from `sJx`.
#[inline]
pub const fn decode_sjx(word: u32) -> i32 {
    (word as i32) >> 8
}

/// `CloseUpvals` register cutoff that closes wide slots only.
pub(crate) const NO_FAST_REG: u8 = 255;
/// Set in the operand `c` of `Call` when no register holds a receiver. The call fills it in,
/// which saves an instruction in front of every call that is not a method call.
pub(crate) const NO_RECEIVER: u8 = 1;
/// The operand `bx` of a `Return` that ignores its register. Most functions that return nothing
/// would otherwise load `undefined` first.
pub(crate) const RETURN_UNDEFINED: u16 = 1;
/// The operand `c` of a `Return` whose `a` is `value` and `b` is `done`, returning an iterator
/// result object or filling a sync `for-of` loop directly.
pub(crate) const RETURN_ITER_RESULT: u8 = 1;

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg3(u32);

impl Reg3 {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn c(self) -> u8 {
        decode_c(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg2(u32);

impl Reg2 {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        decode_b(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg2Imm8(u32);

impl Reg2Imm8 {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn imm(self) -> i8 {
        decode_imm8(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg2ImmU8(u32);

impl Reg2ImmU8 {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn imm(self) -> u8 {
        decode_c(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg2Ic(u32);

impl Reg2Ic {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn ic(self) -> u8 {
        decode_c(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg1BxReg(u32);

impl Reg1BxReg {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn src(self) -> u16 {
        decode_bx(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg1Sbx(u32);

impl Reg1Sbx {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn sbx(self) -> i16 {
        decode_sbx(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Reg1Bx(u32);

impl Reg1Bx {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn bx(self) -> u16 {
        decode_bx(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct BinaryConstOperands(u32);

impl BinaryConstOperands {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn b(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn sub(self) -> u8 {
        decode_c(self.0)
    }

    // Proof/test helper; dispatch branches on `sub()` directly so MIR keeps identical select order.
    // Reusing `self.sub()` keeps both paths bound to the same byte extraction and mask constant.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) const fn const_on_left(self) -> bool {
        self.sub() & BINARY_CONST_LEFT != 0
    }

    // Proof/test helper; dispatch decodes from its local `sub` so LLVM shares one shift-and-mask.
    // Reusing `self.sub()` keeps both paths bound to the same byte extraction and mask constant.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) const fn op(self) -> Option<BinaryConstOp> {
        BinaryConstOp::from_u8(self.sub() & !BINARY_CONST_LEFT)
    }

    #[inline(always)]
    pub(crate) const fn const_idx(payload: u32) -> usize {
        payload as usize
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ReturnOperands(u32);

impl ReturnOperands {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn bx(self) -> u16 {
        decode_bx(self.0)
    }

    // Proof/test helper; dispatch branches on `bx()` directly so LLVM keeps the 3-way `br_table`
    // and identical CFG block order in `run_u32`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) const fn is_reg(self) -> bool {
        self.bx() == 0
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) const fn is_undefined(self) -> bool {
        self.bx() == RETURN_UNDEFINED
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) const fn iter_done_reg(self) -> u8 {
        self.bx() as u8
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct CallOperands(u32);

impl CallOperands {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn argc(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn c(self) -> u8 {
        decode_c(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ConstructOperands(u32);

impl ConstructOperands {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn a(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn argc(self) -> u8 {
        decode_b(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct LoadPrimsOperands(u32);

impl LoadPrimsOperands {
    #[inline(always)]
    pub(crate) const fn decode(word: u32) -> Self {
        Self(word)
    }

    #[inline(always)]
    pub(crate) const fn base(self) -> u8 {
        decode_a(self.0)
    }

    #[inline(always)]
    pub(crate) const fn count(self) -> u8 {
        decode_b(self.0)
    }

    #[inline(always)]
    pub(crate) const fn prim(self) -> u8 {
        decode_c(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reg3_and_reg2_layouts_round_trip() {
        let w = encode_abc(Opcode::Add, 0, 127, 255);
        let reg3 = Reg3::decode(w);
        assert_eq!((reg3.a(), reg3.b(), reg3.c()), (0, 127, 255));
        let reg2 = Reg2::decode(w);
        assert_eq!((reg2.a(), reg2.b()), (0, 127));
        let imm_u8 = Reg2ImmU8::decode(w);
        assert_eq!((imm_u8.a(), imm_u8.b(), imm_u8.imm()), (0, 127, 255));
        let ic = Reg2Ic::decode(w);
        assert_eq!((ic.a(), ic.b(), ic.ic()), (0, 127, 255));

        let min = Reg2Imm8::decode(encode_abci(Opcode::AddIntImm, 3, 254, i8::MIN));
        assert_eq!((min.a(), min.b(), min.imm()), (3, 254, -128));
        let max = Reg2Imm8::decode(encode_abci(Opcode::UpdateNumeric, 255, 0, i8::MAX));
        assert_eq!((max.a(), max.b(), max.imm()), (255, 0, 127));
    }

    #[test]
    fn bx_and_sbx_layouts_round_trip() {
        let w = encode_abx(Opcode::Mov, 7, 0x0500);
        let bx_reg = Reg1BxReg::decode(w);
        assert_eq!((bx_reg.a(), bx_reg.src()), (7, 0x0500));
        let bx = Reg1Bx::decode(w);
        assert_eq!((bx.a(), bx.bx()), (7, 0x0500));

        let min = Reg1Sbx::decode(encode_abx(Opcode::LoadSmi, 9, i16::MIN as u16));
        assert_eq!((min.a(), min.sbx()), (9, i16::MIN));
        let minus_one = Reg1Sbx::decode(encode_abx(Opcode::LoadSmi, 9, -1i16 as u16));
        assert_eq!((minus_one.a(), minus_one.sbx()), (9, -1));
    }

    #[test]
    fn binary_const_return_and_call_layouts_round_trip() {
        let b = BinaryConstOperands::decode(encode_abc(
            Opcode::BinaryConst,
            4,
            5,
            BinaryConstOp::Sub as u8 | BINARY_CONST_LEFT,
        ));
        assert_eq!((b.a(), b.b()), (4, 5));
        assert_eq!(b.sub(), BinaryConstOp::Sub as u8 | BINARY_CONST_LEFT);
        assert!(b.const_on_left());
        assert_eq!(b.op(), Some(BinaryConstOp::Sub));
        assert_eq!(BinaryConstOperands::const_idx(42), 42);
        let b_bad = BinaryConstOperands::decode(encode_abc(Opcode::BinaryConst, 4, 5, 0x7F));
        assert!(!b_bad.const_on_left());
        assert_eq!(b_bad.op(), None);

        let reg = ReturnOperands::decode(encode_abx(Opcode::Return, 2, 0));
        assert_eq!((reg.a(), reg.bx()), (2, 0));
        assert!(reg.is_reg());
        assert!(!reg.is_undefined());
        let undefined = ReturnOperands::decode(encode_abx(Opcode::Return, 0, RETURN_UNDEFINED));
        assert_eq!(undefined.bx(), RETURN_UNDEFINED);
        assert!(!undefined.is_reg());
        assert!(undefined.is_undefined());
        let iter = ReturnOperands::decode(encode_abc(Opcode::Return, 6, 9, RETURN_ITER_RESULT));
        assert_eq!(iter.a(), 6);
        assert!(!iter.is_reg());
        assert!(!iter.is_undefined());
        assert_eq!(iter.iter_done_reg(), 9);
        assert_eq!(iter.bx() as u8, 9);

        let call = CallOperands::decode(encode_abc(Opcode::Call, 3, 4, NO_RECEIVER));
        assert_eq!((call.a(), call.argc(), call.c()), (3, 4, NO_RECEIVER));
        let construct = ConstructOperands::decode(encode_abc(Opcode::Construct, 8, 2, 0));
        assert_eq!((construct.a(), construct.argc()), (8, 2));
        let prims = LoadPrimsOperands::decode(encode_abc(Opcode::LoadPrims, 10, 255, 4));
        assert_eq!((prims.base(), prims.count(), prims.prim()), (10, 255, 4));
    }
}
