// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode tables that Wind's runtime and Gale's compiler both use.

use crate::compiler::bytecode::Opcode;

/// The whole compiler rests on these tables, so each names every opcode: one that Wind adds must
/// stop the build here, not become an instruction of the wrong length.
pub fn len_of(op: Opcode) -> usize {
    match op {
        Opcode::BinaryConst
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::CmpJmp
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::CmpConstJmp
        | Opcode::GetElemAt
        | Opcode::SetElemAt
        | Opcode::AddWrap
        | Opcode::SetGlobalSlot
        | Opcode::StepLtJmp
        // The jumps behind it are instructions of their own.
        | Opcode::Switch
        | Opcode::CompileLazy
        | Opcode::Ext => 2,
        Opcode::Mov
        | Opcode::LoadConst
        | Opcode::LoadSmi
        | Opcode::LoadPrim
        | Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::AddIntImm
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::Neg
        | Opcode::Not
        | Opcode::StrictEq
        | Opcode::Lt
        | Opcode::Le
        | Opcode::Jmp
        | Opcode::JmpIfFalse
        | Opcode::JmpIfTrue
        | Opcode::LtJmpFalse
        | Opcode::LeJmpFalse
        | Opcode::EqJmpFalse
        | Opcode::GetPropIc
        | Opcode::SetPropIc
        | Opcode::GetElem
        | Opcode::SetElem
        | Opcode::GetGlobalIc
        | Opcode::GetUpval
        | Opcode::SetUpval
        | Opcode::Call
        | Opcode::CallMethodIc
        | Opcode::Construct
        | Opcode::Return
        | Opcode::NewObject
        | Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
        | Opcode::UshrImm
        | Opcode::MulImm
        | Opcode::UpdateNumeric
        | Opcode::GetElemRef
        | Opcode::DefinePropIc
        | Opcode::LoadPrims
        | Opcode::GetGlobalSlot
        | Opcode::KeepArguments
        | Opcode::ApplyArguments
        | Opcode::Invalid => 1,
    }
}

/// An arithmetic operation, whichever instruction asks for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}
