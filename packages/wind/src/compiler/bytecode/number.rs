// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The number of each opcode, for the interpreter loop. Matching on the byte itself needs neither
//! a comparison nor a selection first, as turning it into an `Opcode` does.

#![allow(non_upper_case_globals)]

use super::Opcode;

/// A name that is missing here fails the assertion, and one that the loop does not handle is an
/// unused constant. So this is as strict as matching on the `Opcode`.
macro_rules! numbers {
    ($($name:ident)*) => {
        $(pub(crate) const $name: u8 = Opcode::$name as u8;)*
        const COUNT: usize = [$(stringify!($name)),*].len();
    };
}

numbers! {
    Mov LoadConst LoadSmi LoadPrim Add Sub Mul Div Mod AddIntImm BitAnd BitOr BitXor Shl Shr
    Ushr Neg Not StrictEq Lt Le Jmp JmpIfFalse JmpIfTrue LtJmpFalse LeJmpFalse EqJmpFalse
    GetPropIc SetPropIc GetElem SetElem GetGlobalIc GetUpval SetUpval Call CallMethodIc
    Construct Return NewObject Ext BitAndImm BitOrImm BitXorImm ShlImm ShrImm UshrImm MulImm
    BinaryConst LtJmpFalseImm LeJmpFalseImm EqJmpFalseImm AddIntImmJmp UpdateNumeric
    UpdateNumericJmp GetElemRef DefinePropIc CmpJmp CmpImmJmp CmpPrimJmp CompileLazy
    GetGlobalSlot SetGlobalSlot KeepArguments ApplyArguments GetElemAt SetElemAt AddWrap Switch
    StepLtJmp CmpConstJmp LoadPrims InstanceOfJmp
}

// `Invalid` is the only one without an arm of its own.
// Verified code never contains it.
const _: () = assert!(COUNT + 1 == Opcode::COUNT);
