// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::compiler::bytecode::{
    BinaryConstOperands, ChunkBody, ChunkCold, InlineCache, Opcode, PrimKind, RETURN_ITER_RESULT,
    RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2, Reg2Ic, Reg2Imm8, Reg2ImmU8, Reg3,
    ReturnOperands, UpvalueDesc, decode_c, number,
};
use crate::value::Value;

#[inline(always)]
fn make_ret() -> u32 {
    crate::compiler::bytecode::encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)
}

#[inline(always)]
fn make_consts(len: usize) -> Vec<Value> {
    let mut consts = Vec::from([Value::UNDEFINED; 4]);
    consts.truncate(len);
    consts
}

#[inline(always)]
fn make_upvalues(len: usize) -> Vec<UpvalueDesc> {
    let v = UpvalueDesc {
        is_local: true,
        index: 0,
    };
    let mut upvalues = Vec::from([v; 4]);
    upvalues.truncate(len);
    upvalues
}

#[inline(always)]
fn make_cold_atoms(len: usize) -> Option<Box<ChunkCold>> {
    let mut atoms = Vec::from([Atom(0); 4]);
    atoms.truncate(len);
    Some(Box::new(ChunkCold {
        atoms,
        ..ChunkCold::default()
    }))
}

#[inline(always)]
fn make_ics(warm: bool, len: usize) -> (Box<[InlineCache]>, Box<[Atom]>) {
    if warm {
        match len {
            1 => (Box::new([InlineCache::new(Atom(0)); 1]), Box::default()),
            2 => (Box::new([InlineCache::new(Atom(0)); 2]), Box::default()),
            _ => (Box::default(), Box::default()),
        }
    } else {
        match len {
            1 => (Box::default(), Box::new([Atom(0); 1])),
            2 => (Box::default(), Box::new([Atom(0); 2])),
            _ => (Box::default(), Box::default()),
        }
    }
}

macro_rules! build_1word_body {
    ($op_byte:expr) => {{
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let max_regs: u16 = kani::any();
        let word = u32::from_le_bytes([$op_byte, a, b, c]);
        let body = ChunkBody {
            max_regs,
            code: Box::new([word, make_ret()]),
            ..ChunkBody::default()
        };
        (word, max_regs, body)
    }};
}

macro_rules! build_2word_body {
    ($op_byte:expr) => {{
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let word = u32::from_le_bytes([$op_byte, a, b, c]);
        let body = ChunkBody {
            max_regs,
            code: Box::new([word, payload, make_ret()]),
            ..ChunkBody::default()
        };
        (word, payload, max_regs, body)
    }};
}

fn check_reg3_bounds(word: u32, max_regs: u16) -> (usize, usize) {
    let op = Reg3::decode(word);
    let limit = usize::from(max_regs);
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    assert!(a < limit, "Reg3 a register out of bounds");
    assert!(b < limit, "Reg3 b register out of bounds");
    assert!(c < limit, "Reg3 c register out of bounds");
    (a, limit)
}

macro_rules! fast_proof {
    (
        $(#[$meta:meta])*
        fn $name:ident() $body:block
    ) => {
        #[kani::proof]
        $(#[$meta])*
        #[kani::stub(
            <smallvec::SmallVec<[(usize, i64); 8]>>::push,
            crate::compiler::verify::proof::stub_smallvec_push
        )]
        #[kani::stub(
            super::verify_instruction_slow,
            crate::compiler::verify::proof::stub_verify_instruction_slow
        )]
        #[kani::stub(super::check_window, crate::compiler::verify::proof::stub_check_window)]
        #[kani::stub(
            crate::compiler::bytecode::SpanTable::verify_indexed,
            crate::compiler::verify::proof::stub_verify_indexed
        )]
        #[kani::stub(
            super::const_arrays::verify_const_arrays,
            crate::compiler::verify::proof::stub_verify_const_arrays
        )]
        #[kani::stub(
            super::const_arrays::verify_class_defs,
            crate::compiler::verify::proof::stub_verify_class_defs
        )]
        #[kani::stub(
            super::verify_chunk_large,
            crate::compiler::verify::proof::stub_verify_chunk_large
        )]
        #[kani::stub(
            super::reg_oob_error,
            crate::compiler::verify::proof::stub_reg_oob_error
        )]
        #[kani::stub(
            super::window_oob_error,
            crate::compiler::verify::proof::stub_window_oob_error
        )]
        #[kani::stub(
            super::index_oob_error,
            crate::compiler::verify::proof::stub_index_oob_error
        )]
        #[kani::stub(super::invalid, crate::compiler::verify::proof::stub_invalid)]
        #[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
        #[kani::stub(
            super::handler_error,
            crate::compiler::verify::proof::stub_handler_error
        )]
        #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
        fn $name() $body
    };
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg3_arith_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 5);
        let op_byte = match idx {
            0 => number::Add,
            1 => number::Sub,
            2 => number::Mul,
            3 => number::Div,
            _ => number::Mod,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let (dst, limit) = check_reg3_bounds(word, max_regs);
        kani::cover!(
            op_byte == number::Add && dst + 1 == limit,
            "Add uses the highest register"
        );
        kani::cover!(
            op_byte == number::Sub && dst + 1 == limit,
            "Sub uses the highest register"
        );
        kani::cover!(
            op_byte == number::Mul && dst + 1 == limit,
            "Mul uses the highest register"
        );
        kani::cover!(
            op_byte == number::Div && dst + 1 == limit,
            "Div uses the highest register"
        );
        kani::cover!(
            op_byte == number::Mod && dst + 1 == limit,
            "Mod uses the highest register"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg3_bit_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 6);
        let op_byte = match idx {
            0 => number::BitAnd,
            1 => number::BitOr,
            2 => number::BitXor,
            3 => number::Shl,
            4 => number::Shr,
            _ => number::Ushr,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let (dst, limit) = check_reg3_bounds(word, max_regs);
        kani::cover!(
            op_byte == number::BitAnd && dst + 1 == limit,
            "BitAnd uses the highest register"
        );
        kani::cover!(
            op_byte == number::BitOr && dst + 1 == limit,
            "BitOr uses the highest register"
        );
        kani::cover!(
            op_byte == number::BitXor && dst + 1 == limit,
            "BitXor uses the highest register"
        );
        kani::cover!(
            op_byte == number::Shl && dst + 1 == limit,
            "Shl uses the highest register"
        );
        kani::cover!(
            op_byte == number::Shr && dst + 1 == limit,
            "Shr uses the highest register"
        );
        kani::cover!(
            op_byte == number::Ushr && dst + 1 == limit,
            "Ushr uses the highest register"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg3_cmp_elem_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 6);
        let op_byte = match idx {
            0 => number::StrictEq,
            1 => number::Lt,
            2 => number::Le,
            3 => number::GetElem,
            4 => number::GetElemRef,
            _ => number::SetElem,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let (dst, limit) = check_reg3_bounds(word, max_regs);
        kani::cover!(
            op_byte == number::StrictEq && dst + 1 == limit,
            "StrictEq uses the highest register"
        );
        kani::cover!(
            op_byte == number::Lt && dst + 1 == limit,
            "Lt uses the highest register"
        );
        kani::cover!(
            op_byte == number::Le && dst + 1 == limit,
            "Le uses the highest register"
        );
        kani::cover!(
            op_byte == number::GetElem && dst + 1 == limit,
            "GetElem uses the highest register"
        );
        kani::cover!(
            op_byte == number::GetElemRef && dst + 1 == limit,
            "GetElemRef uses the highest register"
        );
        kani::cover!(
            op_byte == number::SetElem && dst + 1 == limit,
            "SetElem uses the highest register"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg2_imm_bit_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 7);
        let op_byte = match idx {
            0 => number::BitAndImm,
            1 => number::BitOrImm,
            2 => number::BitXorImm,
            3 => number::ShlImm,
            4 => number::ShrImm,
            5 => number::UshrImm,
            _ => number::MulImm,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = Reg2ImmU8::decode(word);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        let b = usize::from(op.b());
        assert!(a < limit, "Reg2ImmU8 a register out of bounds");
        assert!(b < limit, "Reg2ImmU8 b register out of bounds");
        kani::cover!(
            op_byte == number::BitAndImm && a + 1 == limit && op.imm() == u8::MAX,
            "BitAndImm uses the highest register and max immediate"
        );
        kani::cover!(
            op_byte == number::BitOrImm && a + 1 == limit && op.imm() == u8::MAX,
            "BitOrImm uses the highest register and max immediate"
        );
        kani::cover!(
            op_byte == number::BitXorImm && a + 1 == limit && op.imm() == u8::MAX,
            "BitXorImm uses the highest register and max immediate"
        );
        kani::cover!(
            op_byte == number::ShlImm && a + 1 == limit && op.imm() == u8::MAX,
            "ShlImm uses the highest register and max immediate"
        );
        kani::cover!(
            op_byte == number::ShrImm && a + 1 == limit && op.imm() == u8::MAX,
            "ShrImm uses the highest register and max immediate"
        );
        kani::cover!(
            op_byte == number::UshrImm && a + 1 == limit && op.imm() == u8::MAX,
            "UshrImm uses the highest register and max immediate"
        );
        kani::cover!(
            op_byte == number::MulImm && a + 1 == limit && op.imm() == u8::MAX,
            "MulImm uses the highest register and max immediate"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg2_imm8_keep_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 3);
        let op_byte = match idx {
            0 => number::AddIntImm,
            1 => number::UpdateNumeric,
            _ => number::KeepArguments,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let limit = usize::from(max_regs);
        if op_byte == number::KeepArguments {
            let op = Reg2::decode(word);
            let a = usize::from(op.a());
            let b = usize::from(op.b());
            assert!(a < limit, "Reg2 a register out of bounds");
            assert!(b < limit, "Reg2 b register out of bounds");
            kani::cover!(
                op_byte == number::KeepArguments && a + 1 == limit,
                "KeepArguments uses the highest register"
            );
        } else {
            let op = Reg2Imm8::decode(word);
            let a = usize::from(op.a());
            let b = usize::from(op.b());
            assert!(a < limit, "Reg2Imm8 a register out of bounds");
            assert!(b < limit, "Reg2Imm8 b register out of bounds");
            kani::cover!(
                op_byte == number::AddIntImm && a + 1 == limit && op.imm() == i8::MIN,
                "AddIntImm uses the highest register and min immediate"
            );
            kani::cover!(
                op_byte == number::UpdateNumeric && a + 1 == limit && op.imm() == i8::MIN,
                "UpdateNumeric uses the highest register and min immediate"
            );
        }
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg1_bx_reg_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 3);
        let op_byte = match idx {
            0 => number::Mov,
            1 => number::Neg,
            _ => number::Not,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = Reg1BxReg::decode(word);
        let limit = usize::from(max_regs);
        assert!(
            usize::from(op.a()) < limit,
            "Reg1BxReg a register out of bounds"
        );
        assert!(
            usize::from(op.src()) < limit,
            "Reg1BxReg src register out of bounds"
        );
        kani::cover!(
            op_byte == number::Mov && usize::from(op.src()) + 1 == limit && op.src() >= 256,
            "Mov uses the highest 16-bit source register"
        );
        kani::cover!(
            op_byte == number::Neg && usize::from(op.src()) + 1 == limit && op.src() >= 256,
            "Neg uses the highest 16-bit source register"
        );
        kani::cover!(
            op_byte == number::Not && usize::from(op.src()) + 1 == limit && op.src() >= 256,
            "Not uses the highest 16-bit source register"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg1_imm_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 4);
        let op_byte = match idx {
            0 => number::LoadSmi,
            1 => number::LoadPrim,
            2 => number::NewObject,
            _ => number::GetGlobalSlot,
        };
        let (word, max_regs, body) = build_1word_body!(op_byte);
        kani::assume(super::verify_chunk(&body).is_ok());
        let limit = usize::from(max_regs);
        if op_byte == number::LoadSmi {
            let op = Reg1Sbx::decode(word);
            let a = usize::from(op.a());
            assert!(a < limit, "Reg1Sbx a register out of bounds");
            kani::cover!(
                op_byte == number::LoadSmi && a + 1 == limit && op.sbx() == i16::MIN,
                "LoadSmi uses the highest register and min immediate"
            );
        } else if op_byte == number::LoadPrim {
            let op = Reg1Bx::decode(word);
            let a = usize::from(op.a());
            assert!(a < limit, "LoadPrim a register out of bounds");
            assert!(
                op.bx() <= PrimKind::This as u16,
                "LoadPrim immediate out of range"
            );
            if op.bx() == PrimKind::This as u16 {
                assert!(0 < limit, "LoadPrim This requires register zero");
            }
            kani::cover!(
                op_byte == number::LoadPrim
                    && op.bx() == PrimKind::Undefined as u16
                    && a + 1 == limit,
                "LoadPrim undefined uses the highest register"
            );
            kani::cover!(
                op_byte == number::LoadPrim && op.bx() == PrimKind::This as u16 && a + 1 == limit,
                "LoadPrim this uses the highest register"
            );
        } else if op_byte == number::NewObject {
            let op = Reg1Bx::decode(word);
            let a = usize::from(op.a());
            assert!(a < limit, "NewObject a register out of bounds");
            assert!((op.bx() >> 13) <= 4, "NewObject slab class out of range");
            kani::cover!(
                op_byte == number::NewObject && a + 1 == limit && (op.bx() >> 13) == 4,
                "NewObject uses the highest register and slab class"
            );
        } else {
            let op = Reg1Bx::decode(word);
            let a = usize::from(op.a());
            assert!(a < limit, "GetGlobalSlot a register out of bounds");
            kani::cover!(
                op_byte == number::GetGlobalSlot && a + 1 == limit,
                "GetGlobalSlot uses the highest register"
            );
        }
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_load_const_chunk() {
        let consts_len: usize = kani::any();
        kani::assume(consts_len <= 4);
        let (word, max_regs, mut body) = build_1word_body!(number::LoadConst);
        body.consts = make_consts(consts_len);
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = Reg1Bx::decode(word);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        let bx = usize::from(op.bx());
        assert!(a < limit, "LoadConst a register out of bounds");
        assert!(bx < consts_len, "LoadConst index out of bounds");
        kani::cover!(
            a + 1 == limit && bx + 1 == consts_len && consts_len == 4,
            "LoadConst uses the highest register and last constant"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_upval_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 2);
        let op_byte = match idx {
            0 => number::GetUpval,
            _ => number::SetUpval,
        };
        let upvals_len: usize = kani::any();
        kani::assume(upvals_len <= 4);
        let (word, max_regs, mut body) = build_1word_body!(op_byte);
        body.upvalues = make_upvalues(upvals_len);
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = Reg1Bx::decode(word);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        let bx = usize::from(op.bx());
        assert!(a < limit, "Reg1Bx a register out of bounds");
        assert!(bx < upvals_len, "upvalue index out of bounds");
        kani::cover!(
            op_byte == number::GetUpval
                && a + 1 == limit
                && bx + 1 == upvals_len
                && upvals_len == 4,
            "GetUpval uses the highest register and last upvalue"
        );
        kani::cover!(
            op_byte == number::SetUpval
                && a + 1 == limit
                && bx + 1 == upvals_len
                && upvals_len == 4,
            "SetUpval uses the highest register and last upvalue"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_get_global_ic_chunk() {
        let atoms_len: usize = kani::any();
        kani::assume(atoms_len <= 4);
        let (word, max_regs, mut body) = build_1word_body!(number::GetGlobalIc);
        body.cold = make_cold_atoms(atoms_len);
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = Reg1Bx::decode(word);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        let bx = usize::from(op.bx());
        assert!(a < limit, "GetGlobalIc a register out of bounds");
        assert!(bx < atoms_len, "GetGlobalIc atom index out of bounds");
        kani::cover!(
            a + 1 == limit && bx + 1 == atoms_len && atoms_len == 4,
            "GetGlobalIc uses the highest register and last atom"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_reg2_ic_chunk() {
        let idx: usize = kani::any();
        kani::assume(idx < 3);
        let op_byte = match idx {
            0 => number::GetPropIc,
            1 => number::SetPropIc,
            _ => number::DefinePropIc,
        };
        let warm: bool = kani::any();
        let ic_len: usize = kani::any();
        kani::assume(ic_len <= 2);
        let (word, max_regs, mut body) = build_1word_body!(op_byte);
        let (ics, ic_atoms) = make_ics(warm, ic_len);
        body.ics = ics;
        body.ic_atoms = ic_atoms;
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = Reg2Ic::decode(word);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        let b = usize::from(op.b());
        let ic = usize::from(op.ic());
        assert!(a < limit, "Reg2Ic a register out of bounds");
        assert!(b < limit, "Reg2Ic b register out of bounds");
        assert!(ic < ic_len, "Reg2Ic ic index out of bounds");
        kani::cover!(
            !warm
                && op_byte == number::GetPropIc
                && a + 1 == limit
                && ic + 1 == ic_len
                && ic_len == 2,
            "cold GetPropIc uses the highest register and last ic"
        );
        kani::cover!(
            warm
                && op_byte == number::GetPropIc
                && a + 1 == limit
                && ic + 1 == ic_len
                && ic_len == 2,
            "warm GetPropIc uses the highest register and last ic"
        );
        kani::cover!(
            !warm
                && op_byte == number::SetPropIc
                && a + 1 == limit
                && ic + 1 == ic_len
                && ic_len == 2,
            "cold SetPropIc uses the highest register and last ic"
        );
        kani::cover!(
            warm
                && op_byte == number::SetPropIc
                && a + 1 == limit
                && ic + 1 == ic_len
                && ic_len == 2,
            "warm SetPropIc uses the highest register and last ic"
        );
        kani::cover!(
            !warm
                && op_byte == number::DefinePropIc
                && a + 1 == limit
                && ic + 1 == ic_len
                && ic_len == 2,
            "cold DefinePropIc uses the highest register and last ic"
        );
        kani::cover!(
            warm && op_byte == number::DefinePropIc
                && a + 1 == limit
                && ic + 1 == ic_len
                && ic_len == 2,
            "warm DefinePropIc uses the highest register and last ic"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_binary_const_chunk() {
        let consts_len: usize = kani::any();
        kani::assume(consts_len <= 4);
        let (word, payload, max_regs, mut body) = build_2word_body!(number::BinaryConst);
        body.consts = make_consts(consts_len);
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = BinaryConstOperands::decode(word);
        let idx = BinaryConstOperands::const_idx(payload);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        let b = usize::from(op.b());
        assert!(a < limit, "BinaryConst a register out of bounds");
        assert!(b < limit, "BinaryConst b register out of bounds");
        assert!(op.op().is_some(), "BinaryConst sub-opcode is invalid");
        assert!(idx < consts_len, "BinaryConst constant index out of bounds");
        assert!(1 < body.code.len(), "BinaryConst instruction is truncated");
        kani::cover!(
            !op.const_on_left() && a + 1 == limit && idx + 1 == consts_len && consts_len == 4,
            "BinaryConst with operand on left uses highest register and last constant"
        );
        kani::cover!(
            op.const_on_left() && a + 1 == limit && idx + 1 == consts_len && consts_len == 4,
            "BinaryConst with constant on left uses highest register and last constant"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fast_proof! {
    #[kani::unwind(3)]
    fn prove_return_chunk() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let max_regs: u16 = kani::any();
        let word = u32::from_le_bytes([number::Return, a, b, c]);
        let body = ChunkBody {
            max_regs,
            code: Box::new([word]),
            ..ChunkBody::default()
        };
        kani::assume(super::verify_chunk(&body).is_ok());
        let op = ReturnOperands::decode(word);
        let limit = usize::from(max_regs);
        let a = usize::from(op.a());
        assert!(a < limit, "Return a register out of bounds");
        if !op.is_reg() && !op.is_undefined() {
            assert!(
                usize::from(op.iter_done_reg()) < limit,
                "Return iter-result done register out of bounds"
            );
            assert!(
                decode_c(word) == RETURN_ITER_RESULT,
                "Return iter-result flag missing"
            );
        }
        kani::cover!(
            op.is_reg() && a + 1 == limit,
            "Return register uses the highest register"
        );
        kani::cover!(
            op.is_undefined() && a + 1 == limit,
            "Return undefined uses the highest register"
        );
        kani::cover!(
            !op.is_reg() && !op.is_undefined() && usize::from(op.iter_done_reg()) + 1 == limit,
            "Return iter-result uses the highest done register"
        );
        // Skips post-verification drop glue without changing any checked property.
        // The body is not observed after the assertions and cover checks above.
        core::mem::forget(body);
    }
}

fn stub_smallvec_push<A: smallvec::Array>(_jumps: &mut smallvec::SmallVec<A>, _value: A::Item) {
    kani::assert(false, "SmallVec::push reached for a non-jump opcode");
}

fn stub_check_window(_base: u8, _count: u16, _max_regs: u16) -> Result<(), super::JsError> {
    kani::assert(false, "check_window reached for a non-window opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_indexed(
    spans: &crate::compiler::bytecode::SpanTable,
    index: &[crate::compiler::bytecode::Checkpoint],
) -> Result<(), &'static str> {
    kani::assert(
        spans.is_empty() && index.is_empty(),
        "verify_indexed stub only handles empty spans",
    );
    Ok(())
}

fn stub_verify_instruction_slow(
    _body: &ChunkBody,
    _pc: usize,
    _word: u32,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
    _scan_bits: &mut u8,
    _last_iter_step: &mut usize,
) -> Result<usize, super::JsError> {
    kani::assert(
        false,
        "verify_instruction_slow reached for a fast hot opcode",
    );
    Err(crate::parser::PError::stub())
}

fn stub_verify_const_arrays(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_const_arrays reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_class_defs(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_class_defs reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_chunk_large(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_chunk_large reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_reg_oob_error(_regs: &[u8], _max_regs: u16) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_window_oob_error(_base: u8, _count: u16) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_index_oob_error(_idx: u32, _what: &str) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_invalid(_message: impl Into<String>) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_jump_error(_pc: usize, _target: i64, _non_boundary: bool) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_handler_error(_index: usize, _suffix: &str) -> super::JsError {
    crate::parser::PError::stub()
}

fn no_digits(_out: &mut String, _n: u64) {}

#[allow(dead_code)]
fn main() {}
