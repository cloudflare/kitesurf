// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The names of the modules that the Kani proofs compile without the rest of the crate. Both
// bytecode.rs and the proofs include this file, so a new name cannot be missing in one of them.

pub use body::{ChunkBody, ChunkFlags, ExceptionHandler, UpvalueDesc};
pub use cache::{IcKind, InlineCache, PicEntry, PicTable};
pub(crate) use cold::*;
pub use const_array::ConstArray;
pub(crate) use entry::{
    Entry, PROMISE_RESOLVE_ARG_MASK, PROMISE_RESOLVE_CONST, PROMISE_RESOLVE_KIND_MASK,
    PROMISE_RESOLVE_PRIM, PROMISE_RESOLVE_SMI, PROMISE_RESOLVE_UPVAL,
};
pub use isa::{BINARY_CONST_LEFT, BinaryConstOp, ExtOp, Opcode, PrimKind};
pub(crate) use isa::{
    DEFINE_FUNCTION_NAME, DEFINE_OWN, DEFINE_SETTER, HAS_THROUGH_CACHE, ITER_STEP_SKIP_DONE,
    NEW_OBJECT_LEARN, NEW_OBJECT_LOW_MASK, NEW_OBJECT_PRESIZE, PRIM_NULLISH, PRIM_STRICT_NULLISH,
    PRIM_TYPE, PRIM_TYPE_LAST, REGEXP_REPLACE_LIT, REGEXP_TEST_LIT, REST_LENGTH_ONLY,
    REST_MATERIALIZE, SCOPE_FROM_CLOSURE, SPREAD_REST_MODE, SPREAD_TAIL_MODE, TYPEOF_SWITCH_TABLE,
    WIDE_SLOT_BASE, YIELD_RETURN_PATH,
};
pub use known_error::KnownError;
pub(crate) use known_error::{
    CALL_ITER_NEXT, CALL_ITERATOR_METHOD, CHECK_ASYNC_ITERATOR, CHECK_ITERATOR, CHECK_STEP_RESULT,
};
pub use layout::{
    decode_a, decode_b, decode_bx, decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
    encode_abc, encode_abci, encode_abx, encode_sjx,
};
pub(crate) use layout::{
    BinaryConstOperands, CallOperands, ConstructOperands, LoadPrimsOperands, NO_FAST_REG,
    NO_RECEIVER, RETURN_ITER_RESULT, RETURN_UNDEFINED, Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2, Reg2Ic,
    Reg2Imm8, Reg2ImmU8, Reg3, ReturnOperands,
};
pub use operands::CompareTest;
pub(crate) use operands::{ElemIndex, JUMP_WHEN_TRUE, WrapOperand};
pub use spans::SpanTable;
pub(crate) use spans::{Checkpoint, SpanWriter};
