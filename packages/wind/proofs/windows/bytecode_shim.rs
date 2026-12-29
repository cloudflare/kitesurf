// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Bind Wind's real bytecode leaf modules directly for the standalone proof crate.
// Re-exports mirror bytecode.rs so real verifier and layout sources compile unchanged.

use crate::atom::Atom;
use crate::error::Span;
use crate::tuning;
use crate::value::{ChunkId, Value};

#[path = "../../src/compiler/bytecode/body.rs"]
mod body;
pub use body::{ChunkBody, ChunkFlags, ExceptionHandler, UpvalueDesc};
#[path = "../../src/compiler/bytecode/isa.rs"]
mod isa;
pub use isa::{BINARY_CONST_LEFT, BinaryConstOp, ExtOp, Opcode, PrimKind};
pub(crate) use isa::{
    DEFINE_FUNCTION_NAME, DEFINE_OWN, DEFINE_SETTER, HAS_THROUGH_CACHE, ITER_STEP_SKIP_DONE,
    NEW_OBJECT_LEARN, NEW_OBJECT_LOW_MASK, NEW_OBJECT_PRESIZE, PRIM_NULLISH, PRIM_STRICT_NULLISH,
    PRIM_TYPE, PRIM_TYPE_LAST, REGEXP_REPLACE_LIT, REGEXP_TEST_LIT, REST_LENGTH_ONLY,
    REST_MATERIALIZE, SCOPE_FROM_CLOSURE, SPREAD_REST_MODE, SPREAD_TAIL_MODE, TYPEOF_SWITCH_TABLE,
    WIDE_SLOT_BASE, YIELD_RETURN_PATH,
};
#[path = "../../src/compiler/bytecode/layout.rs"]
pub(crate) mod layout;
pub use layout::{
    decode_a, decode_b, decode_bx, decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
    encode_abc, encode_abci, encode_abx, encode_sjx,
};
pub(crate) use layout::{
    BinaryConstOperands, CallOperands, ConstructOperands, LoadPrimsOperands, NO_FAST_REG,
    NO_RECEIVER, RETURN_ITER_RESULT, RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2, Reg2Ic,
    Reg2Imm8, Reg2ImmU8, Reg3, ReturnOperands,
};
#[path = "../../src/compiler/bytecode/cache.rs"]
mod cache;
pub use cache::{IcKind, InlineCache, PicEntry, PicTable};
#[path = "../../src/compiler/bytecode/cold.rs"]
mod cold;
pub(crate) use cold::*;
#[path = "../../src/compiler/bytecode/const_array.rs"]
mod const_array;
pub use const_array::ConstArray;
#[path = "../../src/compiler/bytecode/decode.rs"]
pub(crate) mod decode;
#[path = "../../src/compiler/bytecode/number.rs"]
pub(crate) mod number;
#[path = "../../src/compiler/bytecode/operands.rs"]
mod operands;
pub use operands::CompareTest;
pub(crate) use operands::{ElemIndex, JUMP_WHEN_TRUE, WrapOperand};
#[path = "../../src/compiler/bytecode/known_error.rs"]
mod known_error;
pub(crate) use known_error::CALL_ITER_NEXT;
#[path = "../../src/compiler/bytecode/spans.rs"]
mod spans;
pub use spans::SpanTable;
pub(crate) use spans::Checkpoint;

// Mirror scan_ext from bytecode/entry.rs without pulling Chunk and VerifiedChunkBody into proofs.
// These harnesses leave ChunkFlags::SCAN_VALID unset, so scan_bits does not alter verdicts.
pub(crate) mod entry {
    use super::ExtOp;

    pub(crate) const SCAN_NEW_TARGET: u8 = 1 << 0;
    pub(crate) const SCAN_AWAIT: u8 = 1 << 1;
    pub(crate) const SCAN_EXTRA_ARGS: u8 = 1 << 2;

    pub(crate) fn scan_ext(op: u8) -> u8 {
        if op == ExtOp::Await as u8 {
            return SCAN_AWAIT;
        }
        if op == ExtOp::CallDirectEval as u8 {
            return SCAN_NEW_TARGET | SCAN_EXTRA_ARGS;
        }
        if op == ExtOp::GetNewTarget as u8 || op == ExtOp::SuperConstruct as u8 {
            return SCAN_NEW_TARGET;
        }
        if op == ExtOp::CreateArguments as u8
            || op == ExtOp::RestParams as u8
            || op == ExtOp::GetArgumentsLength as u8
            || op == ExtOp::GetArgument as u8
            || op == ExtOp::CallSpread as u8
            || op == ExtOp::ConstructSpread as u8
        {
            return SCAN_EXTRA_ARGS;
        }
        0
    }
}
