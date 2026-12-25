// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frozen fixed-width 32-bit register bytecode ISA, chunks, and inline caches.

mod known_error;
mod arena;
pub use arena::{ChunkArena, ChunkMark};
pub(crate) use arena::trim_list;
mod constants;
pub use constants::ConstArray;
pub(crate) use constants::{CONST_ARRAY_MIN_LEN, pack_const_array};
mod cold;
pub(crate) use cold::ChunkCold;
mod source_text;
pub use source_text::{SourceText, source_text_from_str, source_text_from_string};
pub(crate) use source_text::WeakSourceText;
mod spans;
pub use spans::SpanTable;
pub(crate) use spans::{Checkpoint, SpanWriter};

pub use known_error::KnownError;
pub(crate) use known_error::{
    CALL_ITER_NEXT, CALL_ITERATOR_METHOD, CHECK_ASYNC_ITERATOR, CHECK_ITERATOR, CHECK_STEP_RESULT,
};

use crate::atom::Atom;
use crate::error::Span;
use crate::tuning;
use crate::value::{ChunkId, Value};

mod cache;
pub(crate) mod entry;
pub(crate) mod number;
pub use cache::{IcKind, InlineCache, PicEntry, PicTable};
pub(crate) use entry::{Entry, NO_RECEIVER, RETURN_ITER_RESULT, RETURN_UNDEFINED};
mod operands;
pub use operands::CompareTest;
pub(crate) use operands::{ElemIndex, JUMP_WHEN_TRUE, WrapOperand};

/// The 39 hot opcodes plus `Ext` (40 arms total) for the `run_u32` `br_table`.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opcode {
    Mov = 0,
    LoadConst = 1,
    LoadSmi = 2,
    LoadPrim = 3,
    Add = 4,
    Sub = 5,
    Mul = 6,
    Div = 7,
    Mod = 8,
    AddIntImm = 9,
    BitAnd = 10,
    BitOr = 11,
    BitXor = 12,
    Shl = 13,
    Shr = 14,
    Ushr = 15,
    Neg = 16,
    Not = 17,
    StrictEq = 18,
    Lt = 19,
    Le = 20,
    Jmp = 21,
    JmpIfFalse = 22,
    JmpIfTrue = 23,
    LtJmpFalse = 24,
    LeJmpFalse = 25,
    EqJmpFalse = 26,
    GetPropIc = 27,
    SetPropIc = 28,
    GetElem = 29,
    SetElem = 30,
    GetGlobalIc = 31,
    GetUpval = 32,
    SetUpval = 33,
    Call = 34,
    CallMethodIc = 35,
    Construct = 36,
    Return = 37,
    NewObject = 38,
    Ext = 39,
    BitAndImm = 40,
    BitOrImm = 41,
    BitXorImm = 42,
    ShlImm = 43,
    ShrImm = 44,
    UshrImm = 45,
    MulImm = 46,
    BinaryConst = 47,
    LtJmpFalseImm = 48,
    LeJmpFalseImm = 49,
    EqJmpFalseImm = 50,
    AddIntImmJmp = 51,
    UpdateNumeric = 52,
    UpdateNumericJmp = 53,
    // An update must write through the same reference even if key coercion has side effects.
    // Unlike GetElem, this instruction owns the key temporary and can replace its value.
    GetElemRef = 54,
    DefinePropIc = 55,
    Invalid = 56,
    /// Compares two registers and jumps. The top byte of the second word of these three says
    /// how to compare and which result jumps; the rest is the distance.
    CmpJmp = 57,
    CmpImmJmp = 58,
    CmpPrimJmp = 59,
    CompileLazy = 60,
    /// Global accesses that have resolved their name. Only the running VM writes these two over
    /// `GetGlobalIc` and `SetGlobalIc`, because their operand is a slot of its global table.
    GetGlobalSlot = 61,
    SetGlobalSlot = 62,
    /// These spare `x.apply(y, arguments)` an object. The first still makes one when a call passes
    /// more arguments than were kept free for it, the second when more than `apply` would see it.
    KeepArguments = 63,
    ApplyArguments = 64,
    /// Move an element whose index is computed from a register and a constant, as in `a[i + 1]`,
    /// `a[p >> 2]` and `a[i++]`. The second word is an `ElemIndex`.
    GetElemAt = 65,
    SetElemAt = 66,
    /// `(b + c) | 0` or `(b + c) & 255`, also with `-` or a constant `c`. The second word is a
    /// `WrapOperand`.
    AddWrap = 67,
    /// Finds the clause of a value among constant cases. The second word is the place of the hash
    /// table in the constant pool, and a jump for each of its slots and one for a miss follow.
    Switch = 68,
    /// Steps an integer counter by +1, checks `a < b`, and jumps straight to the body on a hit.
    /// Non-integers or overflow step via the slow path and jump to the `LtJmpFalse` before it.
    StepLtJmp = 69,
    /// Like `CmpPrimJmp`, for a constant in the pool and only forward. The constant is never NaN
    /// or -0, so the bits of the two values nearly always decide.
    CmpConstJmp = 70,
    /// Loads `undefined` or the marker of an uninitialized variable into a row of registers.
    /// Functions declare several variables at once far more often than a single one.
    LoadPrims = 71,
}

/// A number left out would cost every instruction of every program some time: decoding one then
/// takes a branch and a load from a table, where the bytes otherwise are the numbers already.
const _: () = {
    let mut byte = 0;
    while byte <= u8::MAX as usize {
        let expected = if byte < Opcode::COUNT {
            byte
        } else {
            Opcode::Invalid as usize
        };
        assert!(Opcode::from_u8(byte as u8) as usize == expected);
        byte += 1;
    }
};

impl Opcode {
    /// Total number of hot dispatch arms in `run_u32`.
    pub const COUNT: usize = 72;

    /// Decodes the opcode byte from a 32-bit instruction word.
    #[inline]
    pub const fn from_u8(byte: u8) -> Self {
        match byte {
            0 => Self::Mov,
            1 => Self::LoadConst,
            2 => Self::LoadSmi,
            3 => Self::LoadPrim,
            4 => Self::Add,
            5 => Self::Sub,
            6 => Self::Mul,
            7 => Self::Div,
            8 => Self::Mod,
            9 => Self::AddIntImm,
            10 => Self::BitAnd,
            11 => Self::BitOr,
            12 => Self::BitXor,
            13 => Self::Shl,
            14 => Self::Shr,
            15 => Self::Ushr,
            16 => Self::Neg,
            17 => Self::Not,
            18 => Self::StrictEq,
            19 => Self::Lt,
            20 => Self::Le,
            21 => Self::Jmp,
            22 => Self::JmpIfFalse,
            23 => Self::JmpIfTrue,
            24 => Self::LtJmpFalse,
            25 => Self::LeJmpFalse,
            26 => Self::EqJmpFalse,
            27 => Self::GetPropIc,
            28 => Self::SetPropIc,
            29 => Self::GetElem,
            30 => Self::SetElem,
            31 => Self::GetGlobalIc,
            32 => Self::GetUpval,
            33 => Self::SetUpval,
            34 => Self::Call,
            35 => Self::CallMethodIc,
            36 => Self::Construct,
            37 => Self::Return,
            38 => Self::NewObject,
            39 => Self::Ext,
            40 => Self::BitAndImm,
            41 => Self::BitOrImm,
            42 => Self::BitXorImm,
            43 => Self::ShlImm,
            44 => Self::ShrImm,
            45 => Self::UshrImm,
            46 => Self::MulImm,
            47 => Self::BinaryConst,
            48 => Self::LtJmpFalseImm,
            49 => Self::LeJmpFalseImm,
            50 => Self::EqJmpFalseImm,
            51 => Self::AddIntImmJmp,
            52 => Self::UpdateNumeric,
            53 => Self::UpdateNumericJmp,
            54 => Self::GetElemRef,
            55 => Self::DefinePropIc,
            57 => Self::CmpJmp,
            58 => Self::CmpImmJmp,
            59 => Self::CmpPrimJmp,
            60 => Self::CompileLazy,
            61 => Self::GetGlobalSlot,
            62 => Self::SetGlobalSlot,
            63 => Self::KeepArguments,
            64 => Self::ApplyArguments,
            65 => Self::GetElemAt,
            66 => Self::SetElemAt,
            67 => Self::AddWrap,
            68 => Self::Switch,
            69 => Self::StepLtJmp,
            70 => Self::CmpConstJmp,
            71 => Self::LoadPrims,
            _ => Self::Invalid,
        }
    }
}

impl ExtOp {
    /// Decodes the cold sub-opcode byte from an `Opcode::Ext` header.
    pub(crate) const fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::Nop,
            1 => Self::Pow,
            2 => Self::BitNot,
            3 => Self::Pos,
            4 => Self::TypeOf,
            5 => Self::TypeOfGlobal,
            6 => Self::Eq,
            7 => Self::NotEq,
            8 => Self::StrictNotEq,
            9 => Self::Gt,
            10 => Self::Ge,
            11 => Self::In,
            12 => Self::InstanceOf,
            13 => Self::DeleteProp,
            14 => Self::DeleteElem,
            15 => Self::SetGlobalIc,
            16 => Self::DeclareGlobalVar,
            17 => Self::DeclareGlobalLex,
            18 => Self::NewClosure,
            19 => Self::NewArray,
            20 => Self::NewArrayWithSpread,
            21 => Self::NewRegExp,
            22 => Self::Throw,
            23 => Self::CheckTdz,
            24 => Self::CloseUpvals,
            25 => Self::GetIter,
            26 => Self::IterNext,
            27 => Self::IterClose,
            28 => Self::ForInStart,
            29 => Self::ForInNext,
            30 => Self::DefineDataProp,
            31 => Self::DefineGetter,
            32 => Self::DefineSetter,
            33 => Self::DefineComputedProp,
            34 => Self::SetProto,
            35 => Self::CopyDataProps,
            36 => Self::CreateClass,
            37 => Self::GetSuperProp,
            38 => Self::SetHomeObject,
            39 => Self::SuperConstruct,
            40 => Self::InitFields,
            41 => Self::AddJoin,
            42 => Self::ToAddPrim,
            43 => Self::CallSpread,
            44 => Self::ConstructSpread,
            45 => Self::CallDirectEval,
            46 => Self::PushScope,
            47 => Self::FindScope,
            48 => Self::Yield,
            49 => Self::YieldStar,
            50 => Self::Await,
            51 => Self::GetNewTarget,
            52 => Self::GetImportMeta,
            53 => Self::DynamicImport,
            54 => Self::CreateArguments,
            55 => Self::RestParams,
            56 => Self::Debugger,
            57 => Self::JmpIfNullish,
            58 => Self::JmpIfNotNullish,
            59 => Self::ToPropertyKey,
            60 => Self::ToObject,
            61 => Self::TemplateConcat,
            62 => Self::GetWideLocal,
            63 => Self::SetWideLocal,
            64 => Self::GetSuperBase,
            65 => Self::GetSuperElem,
            66 => Self::SetSuperElem,
            67 => Self::CreatePrivateKey,
            68 => Self::GetPrivateKey,
            69 => Self::SetPrivateKey,
            70 => Self::HasPrivateKey,
            71 => Self::DefinePrivateKey,
            72 => Self::ScopeGet,
            73 => Self::ScopeSet,
            74 => Self::ScopeThis,
            75 => Self::ScopeDelete,
            76 => Self::GlobalDelete,
            77 => Self::VariableScope,
            79 => Self::CheckObject,
            78 => Self::GetTemplate,
            80 => Self::LoadConstWide,
            81 => Self::NewRegExpRegs,
            82 => Self::IterOpen,
            83 => Self::IterStep,
            84 => Self::IterSkipClose,
            85 => Self::IterStepPair,
            86 => Self::GetArgumentsLength,
            87 => Self::GetArgument,
            88 => Self::NewConstArray,
            89 => Self::MulMod,
            90 => Self::AppendLocal,
            91 => Self::SealTail,
            92 => Self::AsyncIterOpen,
            93 => Self::AsyncIterStep,
            94 => Self::UnpackArray,
            _ => return None,
        })
    }
}

/// Binary sub-opcode packed into `BinaryConst` header `c` byte.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinaryConstOp {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Div = 3,
    Mod = 4,
    BitAnd = 5,
    BitOr = 6,
    BitXor = 7,
    Shl = 8,
    Shr = 9,
    Ushr = 10,
    StrictEq = 11,
    Lt = 12,
    Le = 13,
    /// `ToNumeric(left) - right` for `++`/`--`, which must not concatenate strings or mix
    /// BigInts like `+`; subtracting 0 is ToNumeric alone and keeps -0.
    NumericSub = 14,
    Eq = 15,
    NotEq = 16,
    StrictNotEq = 17,
    Gt = 18,
    Ge = 19,
}

/// Header flag marking a `BinaryConst` whose constant is the left operand.
pub const BINARY_CONST_LEFT: u8 = 0x80;

// DefineComputedProp normally infers attributes from the target. Explicit descriptors
// use the low PropertyFlags bits and distinguish a setter from a partial getter.
pub(crate) const DEFINE_OWN: u8 = 1 << 7;
pub(crate) const DEFINE_SETTER: u8 = 1 << 6;

pub(crate) const SCOPE_FROM_CLOSURE: u8 = 0xFE;
/// Marks a `HasPrivateKey` that names a cache instead of the register with the key. It shares
/// the cache with the accesses that usually follow such a check.
pub(crate) const HAS_THROUGH_CACHE: u8 = 1;

impl BinaryConstOp {
    /// Decodes a packed sub-opcode byte, rejecting unknown values.
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        Some(match raw {
            0 => Self::Add,
            1 => Self::Sub,
            2 => Self::Mul,
            3 => Self::Div,
            4 => Self::Mod,
            5 => Self::BitAnd,
            6 => Self::BitOr,
            7 => Self::BitXor,
            8 => Self::Shl,
            9 => Self::Shr,
            10 => Self::Ushr,
            11 => Self::StrictEq,
            12 => Self::Lt,
            13 => Self::Le,
            14 => Self::NumericSub,
            15 if tuning::COMPARISONS => Self::Eq,
            16 if tuning::COMPARISONS => Self::NotEq,
            17 if tuning::COMPARISONS => Self::StrictNotEq,
            18 if tuning::COMPARISONS => Self::Gt,
            19 if tuning::COMPARISONS => Self::Ge,
            _ => return None,
        })
    }
}

// Yield and YieldStar reserve the high byte above the destination register.
// A return resumes one word past the normal jump to enter cleanup code.
pub(crate) const YIELD_RETURN_PATH: u16 = 1 << 8;
pub(crate) const WIDE_SLOT_BASE: u16 = 256;
pub(crate) const DEFINE_FUNCTION_NAME: u16 = 1;

/// Cold/extended sub-opcodes dispatched through `Opcode::Ext`.
#[repr(u16)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExtOp {
    Nop = 0,
    Pow = 1,
    BitNot = 2,
    Pos = 3,
    TypeOf = 4,
    TypeOfGlobal = 5,
    Eq = 6,
    NotEq = 7,
    StrictNotEq = 8,
    Gt = 9,
    Ge = 10,
    In = 11,
    InstanceOf = 12,
    DeleteProp = 13,
    DeleteElem = 14,
    SetGlobalIc = 15,
    /// `arg0` is 1 when the name is that of a function.
    DeclareGlobalVar = 16,
    DeclareGlobalLex = 17,
    NewClosure = 18,
    NewArray = 19,
    NewArrayWithSpread = 20,
    NewRegExp = 21,
    Throw = 22,
    CheckTdz = 23,
    /// Fast registers and wide slots grow separately, so each needs its own cutoff.
    /// A zero payload preserves the single-pass compiler's contiguous range from arg0.
    CloseUpvals = 24,
    GetIter = 25,
    IterNext = 26,
    IterClose = 27,
    ForInStart = 28,
    ForInNext = 29,
    DefineDataProp = 30,
    DefineGetter = 31,
    DefineSetter = 32,
    DefineComputedProp = 33,
    SetProto = 34,
    CopyDataProps = 35,
    CreateClass = 36,
    GetSuperProp = 37,
    SetHomeObject = 38,
    SuperConstruct = 39,
    /// Runs the field initializer of the class whose constructor is running. It names no
    /// register, as each may still hold an argument that the constructor has not looked at.
    InitFields = 40,
    /// Joins an addition chain window with `ToPrimitive(Default)` string conversion.
    /// `arg0` is the destination and `payload` packs `start | (count << 8)`.
    AddJoin = 41,
    /// Converts one addition-chain operand to its string form in place.
    /// `arg0` is the register and `payload` repeats it in its low byte.
    ToAddPrim = 42,
    CallSpread = 43,
    ConstructSpread = 44,
    CallDirectEval = 45,
    PushScope = 46,
    FindScope = 47,
    Yield = 48,
    YieldStar = 49,
    Await = 50,
    GetNewTarget = 51,
    GetImportMeta = 52,
    DynamicImport = 53,
    CreateArguments = 54,
    RestParams = 55,
    Debugger = 56,
    JmpIfNullish = 57,
    JmpIfNotNullish = 58,
    ToPropertyKey = 59,
    ToObject = 60,
    TemplateConcat = 61,
    GetWideLocal = 62,
    SetWideLocal = 63,
    GetSuperBase = 64,
    GetSuperElem = 65,
    SetSuperElem = 66,
    CreatePrivateKey = 67,
    GetPrivateKey = 68,
    SetPrivateKey = 69,
    HasPrivateKey = 70,
    DefinePrivateKey = 71,
    ScopeGet = 72,
    ScopeSet = 73,
    ScopeThis = 74,
    ScopeDelete = 75,
    GlobalDelete = 76,
    VariableScope = 77,
    CheckObject = 79,
    GetTemplate = 78,
    LoadConstWide = 80,
    NewRegExpRegs = 81,
    /// These four jump when a built-in iterator needs no call. The registers after the
    /// iterator hold its `next` method and whether it is done.
    IterOpen = 82,
    IterStep = 83,
    IterSkipClose = 84,
    IterStepPair = 85,
    GetArgumentsLength = 86,
    GetArgument = 87,
    NewConstArray = 88,
    MulMod = 89,
    AppendLocal = 90,
    SealTail = 91,
    AsyncIterOpen = 92,
    AsyncIterStep = 93,
    UnpackArray = 94,
}

/// High-byte flag on `ExtOp::IterStep` when `target` is a 1-word `JmpIfTrue` on `exhausted`.
/// Producing an item jumps one word further, skipping the redundant done check in `for-of`.
pub(crate) const ITER_STEP_SKIP_DONE: u32 = 1 << 24;
/// High byte of `ExtOp::RestParams` when the function only reads `rest.length`.
/// `loop_ops::run` writes `argc - leading` without reserving extra slots.
pub(crate) const REST_LENGTH_ONLY: u8 = 0xFF;
/// High byte of `ExtOp::NewRegExp` for `x.replace(/lit/flags, y)`.
/// `loop_ops::run` writes the result without allocating a `RegExp`.
pub(crate) const REGEXP_REPLACE_LIT: u8 = 1;
/// High byte of `ExtOp::NewRegExp` for `/lit/flags.test(inert)`.
/// `loop_ops::run` writes the result without allocating a `RegExp`.
pub(crate) const REGEXP_TEST_LIT: u8 = 2;
/// High byte of `ExtOp::RestParams` to materialize a kept rest array on demand.
/// `loop_ops::run` skips it once the destination register holds an object.
pub(crate) const REST_MATERIALIZE: u8 = 0xFE;
/// `b2` mode of `CallSpread`/`ConstructSpread` for trailing kept rest arguments.
/// `b0..b0+b1` hold unboxed prefix args, `arg0>>8` is `obj_reg`, `b3` is `leading`.
pub(crate) const SPREAD_REST_MODE: u8 = 2;
/// `b2` mode of `CallSpread`/`ConstructSpread` for one trailing spread expression.
/// `b0..b0+b1` hold unboxed prefix args and `b0+b1` holds the spread iterable.
pub(crate) const SPREAD_TAIL_MODE: u8 = 3;

/// Operand of `CmpPrimJmp` that matches `undefined` and `null`, as `== null` does.
pub(crate) const PRIM_NULLISH: u16 = 6;
pub(crate) const PRIM_STRICT_NULLISH: u16 = 7;
/// From here on the operand of `CmpPrimJmp` numbers a type in the order of `TYPE_NAMES`. Scripts
/// ask for the type of a value to test it, and need no string for that.
pub(crate) const PRIM_TYPE: u16 = 8;
pub(crate) const PRIM_TYPE_LAST: u16 = PRIM_TYPE + 7;

/// Second word of `Opcode::Switch` when its eight jumps are indexed directly by `typeof`.
/// Constant-table starts are indices into `consts`, so `u32::MAX` never collides with them.
pub(crate) const TYPEOF_SWITCH_TABLE: u32 = u32::MAX;

/// Immediate operand tags for `Opcode::LoadPrim`.
#[repr(u16)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrimKind {
    Undefined = 0,
    Null = 1,
    False = 2,
    True = 3,
    Empty = 4,
    This = 5,
}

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

/// Upvalue capture descriptor resolved by scope analysis.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UpvalueDesc {
    pub is_local: bool,
    pub index: u16,
}

/// Zero-cost exception handler table entry for `try`/`catch`/`finally`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExceptionHandler {
    pub try_start: u32,
    pub try_end: u32,
    pub handler_pc: u32,
    pub catch_reg: u8,
    pub is_finally: bool,
}

/// Function kind flags stored on `ChunkBody`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ChunkFlags(pub u16);

impl ChunkFlags {
    pub const STRICT: u16 = 1 << 0;
    pub const ARROW: u16 = 1 << 1;
    pub const GENERATOR: u16 = 1 << 2;
    pub const ASYNC: u16 = 1 << 3;
    pub const CONSTRUCTOR: u16 = 1 << 4;
    pub const DERIVED_CTOR: u16 = 1 << 5;
    pub const HAS_DYNAMIC_ENV: u16 = 1 << 6;
    pub const NEEDS_ARGUMENTS: u16 = 1 << 7;
    pub const HAS_RUN: u16 = 1 << 8;
    /// Concise method or accessor: non-constructible and no own prototype.
    pub const METHOD: u16 = 1 << 9;
    pub(crate) const SCAN_VALID: u16 = 1 << 10;
    pub(crate) const SCAN_NEW_TARGET: u16 = 1 << 11;
    pub(crate) const SCAN_AWAIT: u16 = 1 << 12;
    pub(crate) const SCAN_EXTRA_ARGS: u16 = 1 << 13;
    pub(crate) const SCAN_MASK: u16 =
        Self::SCAN_VALID | Self::SCAN_NEW_TARGET | Self::SCAN_AWAIT | Self::SCAN_EXTRA_ARGS;
    /// Made by `bind`, or the parameters of a generator. Neither is code that a call can run.
    /// The two never meet, so they share the bit.
    pub(crate) const BOUND: u16 = 1 << 15;

    /// Returns `true` when `flag` is set.
    #[inline]
    pub const fn has(self, flag: u16) -> bool {
        (self.0 & flag) != 0
    }
}

/// Compiled bytecode payload for a script, module, or function.
#[derive(Clone, Debug)]
pub struct ChunkBody {
    pub name: Atom,
    /// The name that a function without one gets from where it is defined, as in `f = () => 1`.
    /// Apart from `name`, which stack traces print and which can stand for `eval` code.
    pub inferred_name: Atom,
    pub flags: ChunkFlags,
    pub param_count: u16,
    pub length: u16,
    pub max_regs: u16,
    pub code: Box<[u32]>,
    pub consts: Vec<Value>,
    pub ics: Box<[InlineCache]>,
    pub(crate) ic_atoms: Box<[Atom]>,
    pub pics: Box<[PicTable]>,
    pub upvalues: Vec<UpvalueDesc>,
    pub spans: SpanTable,
    pub source_span: Span,
    pub(crate) cold: Option<Box<ChunkCold>>,
    pub expected_slots: u8,
    pub ctor_samples: u8,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<ChunkBody>() == 104);

impl ChunkBody {
    pub(crate) fn referenced_atoms(&self) -> impl Iterator<Item = Atom> + '_ {
        [self.name, self.inferred_name]
            .into_iter()
            .chain(self.atoms().iter().copied())
            .chain(self.ic_atoms.iter().copied())
            .chain(self.ics.iter().map(|ic| ic.atom))
    }

    /// The entry in the lazy store that this stub stands for.
    /// Once the function is compiled, nothing in the chunk refers to the entry.
    pub(crate) fn lazy_id(&self) -> Option<u32> {
        match self.code[..] {
            [word, id, ..] if decode_op(word) == Opcode::CompileLazy => Some(id),
            _ => None,
        }
    }

    /// Memory of the chunk and its lists. Its caches can grow while the code runs, so a
    /// collection measures it again.
    fn bytes(&self) -> usize {
        fn list<T>(items: &Vec<T>) -> usize {
            items.capacity() * core::mem::size_of::<T>()
        }
        core::mem::size_of::<Self>()
            + core::mem::size_of_val(&*self.code)
            + list(&self.consts)
            + core::mem::size_of_val(&*self.ics)
            + core::mem::size_of_val(&*self.ic_atoms)
            + core::mem::size_of_val(&*self.pics)
            + list(&self.upvalues)
            + self.spans.bytes()
            + self.cold.as_deref().map_or(0, ChunkCold::bytes)
    }

    /// What the property `name` of a function with this code starts with.
    pub(crate) fn property_name(&self) -> Atom {
        if self.name.is_invalid() {
            self.inferred_name
        } else {
            self.name
        }
    }

    /// Names an anonymous function. Doing that for every closure instead would give each of
    /// them properties, and a `prototype`, that hardly anybody looks at.
    pub(crate) fn infer_name(&mut self, name: Atom) -> bool {
        let anonymous = self.property_name().is_invalid();
        if anonymous {
            self.inferred_name = name;
        }
        anonymous
    }
}

impl Default for ChunkBody {
    fn default() -> Self {
        Self {
            name: Atom::INVALID,
            inferred_name: Atom::INVALID,
            flags: ChunkFlags(0),
            param_count: 0,
            length: 0,
            max_regs: 1,
            code: Box::default(),
            consts: Vec::new(),
            ics: Box::default(),
            ic_atoms: Box::default(),
            pics: Box::default(),
            upvalues: Vec::new(),
            spans: SpanTable::default(),
            source_span: Span::default(),
            cold: None,
            expected_slots: 0,
            ctor_samples: 0,
        }
    }
}

/// Metadata for a bytecode chunk evicted to `CodeStore`.
#[derive(Clone, Debug)]
pub struct SwappedChunk {
    pub key: u64,
    pub byte_len: u32,
    pub crc32: u32,
    // Swap bytes contain arena IDs, not copies of their referents. The collector and atom
    // reclaimer must see those IDs even when the store cannot restore the chunk yet.
    pub(crate) roots: Box<[Value]>,
    pub(crate) atoms: Box<[Atom]>,
    pub(crate) children: Box<[ChunkId]>,
    // What a closure reads before its name and length become own properties.
    pub(crate) name: Atom,
    pub(crate) inferred_name: Atom,
    pub(crate) length: u16,
    pub(crate) flags: u16,
}

impl SwappedChunk {
    fn bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            + core::mem::size_of_val(&*self.roots)
            + core::mem::size_of_val(&*self.atoms)
            + core::mem::size_of_val(&*self.children)
    }
}

/// Resident or swapped storage state (illegal mixed states unrepresentable).
#[derive(Clone, Debug)]
pub enum ChunkStorage {
    Resident(Box<ChunkBody>),
    Swapped(Box<SwappedChunk>),
    Lazy(u32),
    /// Nothing could run the code any more. The name stays while a stack trace mentions the
    /// chunk, and without a name the place in the table is free.
    Freed(Atom),
}

/// Arena slot holding a compiled chunk. The running frames are what protects one from eviction,
/// because counting them here would add two writes to every call.
#[derive(Clone, Debug)]
pub struct Chunk {
    pub(crate) entry: Entry,
    /// All functions of a script share it.
    /// A bundle has tens of thousands of them.
    pub source_url: Option<std::sync::Arc<str>>,
    /// The script and where the text of the function is in it. It stays when the body is
    /// stored away.
    pub text: Option<(SourceText, Span)>,
    pub(crate) prologue: Option<Box<Prologue>>,
    /// Whether this is engine code that was compiled after code of the page.
    is_late_builtin: bool,
    /// Marks a `new Function` chunk so `toString` inserts `anonymous` into its slice.
    /// Keeping the flag here avoids defining any property on the closure at creation.
    pub(crate) anonymous_source: bool,
    /// Pressure rounds that still leave this chunk alone after it was restored.
    pub(crate) spare_rounds: u8,
    pub storage: ChunkStorage,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Chunk>() == 48);

/// Where the body of a generator starts after the code for its parameters, and the chunk with
/// only that code, which the first call creates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Prologue {
    pub(crate) end: u32,
    pub(crate) chunk: Option<ChunkId>,
}

impl Chunk {
    /// Wraps a resident `ChunkBody`.
    pub fn resident(body: ChunkBody) -> Self {
        Self::with_storage(ChunkStorage::Resident(Box::new(body)))
    }
    pub(crate) fn lazy(lazy_id: u32) -> Self {
        Self::with_storage(ChunkStorage::Lazy(lazy_id))
    }

    fn with_storage(storage: ChunkStorage) -> Self {
        Self {
            entry: Entry::default(),
            source_url: None,
            text: None,
            prologue: None,
            is_late_builtin: false,
            anonymous_source: false,
            spare_rounds: 0,
            storage,
        }
    }

    /// Returns a shared reference if the chunk is resident.
    #[inline]
    pub fn as_resident(&self) -> Option<&ChunkBody> {
        match &self.storage {
            ChunkStorage::Resident(body) => Some(body),
            ChunkStorage::Lazy(_) | ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => None,
        }
    }

    /// Returns a mutable reference if the chunk is resident.
    #[inline]
    pub fn as_resident_mut(&mut self) -> Option<&mut ChunkBody> {
        match &mut self.storage {
            ChunkStorage::Resident(body) => Some(body),
            ChunkStorage::Lazy(_) | ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => None,
        }
    }

    /// Returns the compiled function name, also while the chunk is evicted.
    pub(crate) fn name(&self) -> Atom {
        match &self.storage {
            ChunkStorage::Resident(body) => body.name,
            ChunkStorage::Swapped(meta) => meta.name,
            ChunkStorage::Lazy(_) => Atom::INVALID,
            ChunkStorage::Freed(name) => *name,
        }
    }

    /// What the property `name` of a function with this code starts with, also while evicted.
    pub(crate) fn property_name(&self) -> Atom {
        match &self.storage {
            ChunkStorage::Resident(body) => body.property_name(),
            ChunkStorage::Swapped(meta) => {
                if meta.name.is_invalid() {
                    meta.inferred_name
                } else {
                    meta.name
                }
            }
            ChunkStorage::Lazy(_) => Atom::INVALID,
            ChunkStorage::Freed(name) => *name,
        }
    }

    /// Returns the parameter length of the code, also while the chunk is evicted.
    pub(crate) fn length(&self) -> u16 {
        match &self.storage {
            ChunkStorage::Resident(body) => body.length,
            ChunkStorage::Swapped(meta) => meta.length,
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => 0,
        }
    }

    /// Returns the flags of the code, or `None` when nothing of it is left.
    pub(crate) fn flags(&self) -> Option<ChunkFlags> {
        match &self.storage {
            ChunkStorage::Resident(body) => Some(body.flags),
            ChunkStorage::Swapped(meta) => Some(ChunkFlags(meta.flags)),
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => None,
        }
    }

    /// Values that live as long as the code. An evicted chunk still has them, because the
    /// stored bytes only name them.
    pub(crate) fn constants(&self) -> &[Value] {
        match &self.storage {
            ChunkStorage::Resident(body) => &body.consts,
            ChunkStorage::Swapped(meta) => &meta.roots,
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => &[],
        }
    }

    /// The chunks that this one can start or create functions of. They do not know it in turn,
    /// so a function outlives the script that created it.
    pub(crate) fn parts(&self) -> impl Iterator<Item = ChunkId> + '_ {
        let children: &[ChunkId] = match &self.storage {
            ChunkStorage::Resident(body) => body.child_chunks(),
            ChunkStorage::Swapped(meta) => &meta.children,
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => &[],
        };
        let prologue = self.prologue.as_deref().and_then(|prologue| prologue.chunk);
        children.iter().copied().chain(prologue)
    }

    /// Memory that this chunk's code owns, for callers outside this crate.
    pub fn memory_bytes(&self) -> usize {
        self.bytes()
    }

    /// Memory that goes away with the code, except for the text, which chunks share.
    /// The place in the table is not part of it.
    pub(crate) fn bytes(&self) -> usize {
        match &self.storage {
            ChunkStorage::Resident(body) => body.bytes(),
            ChunkStorage::Swapped(meta) => meta.bytes(),
            ChunkStorage::Lazy(_) | ChunkStorage::Freed(_) => 0,
        }
    }
}
