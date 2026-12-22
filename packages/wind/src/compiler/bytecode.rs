// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frozen fixed-width 32-bit register bytecode ISA, chunks, and inline caches.

mod known_error;
mod source_text;

pub use known_error::KnownError;
pub(crate) use known_error::{
    CALL_ITERATOR_METHOD, CHECK_ASYNC_ITERATOR, CHECK_ITERATOR, CHECK_STEP_RESULT,
};

use crate::atom::Atom;
use crate::error::Span;
use crate::value::{ChunkId, ShapeId, Value};

mod entry;
pub(crate) use entry::{Entry, NO_RECEIVER, RETURN_UNDEFINED};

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
}

impl Opcode {
    /// Total number of hot dispatch arms in `run_u32`.
    pub const COUNT: usize = 65;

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
}

/// Header flag marking a `BinaryConst` whose constant is the left operand.
pub const BINARY_CONST_LEFT: u8 = 0x80;

// DefineComputedProp normally infers attributes from the target. Explicit descriptors
// use the low PropertyFlags bits and distinguish a setter from a partial getter.
pub(crate) const DEFINE_OWN: u8 = 1 << 7;
pub(crate) const DEFINE_SETTER: u8 = 1 << 6;

pub(crate) const SCOPE_FROM_CLOSURE: u8 = 0xFE;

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
    /// These three jump when a built-in iterator needs no call. The registers after the
    /// iterator hold its `next` method and whether it is done.
    IterOpen = 82,
    IterStep = 83,
    IterSkipClose = 84,
}

/// How `CmpJmp` and `CmpImmJmp` compare their operands.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CompareTest {
    StrictEq = 0,
    LooseEq = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
}

impl CompareTest {
    /// Reads the comparison from the second word of an instruction.
    #[inline(always)]
    pub(crate) const fn from_payload(payload: u32) -> Option<Self> {
        Some(match (payload >> 24) & 0x7F {
            0 => Self::StrictEq,
            1 => Self::LooseEq,
            2 => Self::Lt,
            3 => Self::Le,
            4 => Self::Gt,
            5 => Self::Ge,
            _ => return None,
        })
    }
}

/// Set in the second word of a compare-and-jump instruction that jumps on a true result.
pub(crate) const JUMP_WHEN_TRUE: u32 = 1 << 31;
/// Operand of `CmpPrimJmp` that matches `undefined` and `null`, as `== null` does.
pub(crate) const PRIM_NULLISH: u16 = 6;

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

/// Parameterized CacheIR-style IC entry kinds.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum IcKind {
    #[default]
    Uninitialized = 0,
    OwnInline = 1,
    OwnOverflow = 2,
    ProtoConst = 3,
    TransitionInline = 4,
    ArrayLength = 5,
    StringLength = 6,
    HostDirect = 7,
    Polymorphic = 8,
    Megamorphic = 9,
    Dictionary = 10,
    /// A name that a string never has itself, unlike `length` and its indices. Every string
    /// shares one prototype, so the lookup needs nothing but the name.
    StringMember = 11,
    /// The object has or inherits an accessor. The site keeps no function, because the getter
    /// and the setter share it, and either can be replaced while the shape stays the same.
    Accessor = 12,
    /// The `length` of a typed array, which is not among its properties. The shape only says
    /// that nobody has given the object another one.
    TypedLength = 13,
    /// Adds a property that does not fit in the cell of its object. Constructors with many
    /// fields do this for all but the first few.
    TransitionOverflow = 14,
}

/// 16-byte power-of-2 inline cache slot (zero STLF stalls).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct InlineCache {
    pub atom: Atom,
    pub shape: ShapeId,
    pub slot_or_pic: u32,
    pub aux: u32,
}

const _: () = assert!(core::mem::size_of::<InlineCache>() == 16);

impl InlineCache {
    /// Creates an uninitialized IC slot for `atom`.
    #[inline]
    pub const fn new(atom: Atom) -> Self {
        Self {
            atom,
            shape: ShapeId::EMPTY,
            slot_or_pic: 0,
            aux: 0,
        }
    }

    /// Returns the `IcKind` stored in the low byte of `aux`.
    #[inline]
    pub const fn kind(&self) -> IcKind {
        match (self.aux & 0xFF) as u8 {
            1 => IcKind::OwnInline,
            2 => IcKind::OwnOverflow,
            3 => IcKind::ProtoConst,
            4 => IcKind::TransitionInline,
            5 => IcKind::ArrayLength,
            6 => IcKind::StringLength,
            7 => IcKind::HostDirect,
            8 => IcKind::Polymorphic,
            9 => IcKind::Megamorphic,
            10 => IcKind::Dictionary,
            11 => IcKind::StringMember,
            12 => IcKind::Accessor,
            13 => IcKind::TypedLength,
            14 => IcKind::TransitionOverflow,
            _ => IcKind::Uninitialized,
        }
    }

    /// Packs `kind` (low 8 bits) and `meta` (upper 24 bits) into `aux`.
    #[inline]
    pub const fn pack_aux(kind: IcKind, meta: u32) -> u32 {
        (kind as u32) | (meta << 8)
    }

    /// Extracts the upper 24-bit metadata field from `aux`.
    #[inline]
    pub const fn aux_meta(&self) -> u32 {
        self.aux >> 8
    }
}

/// Single entry inside an 8-entry polymorphic inline cache bucket.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PicEntry {
    pub shape: ShapeId,
    pub slot_or_target: u32,
    pub aux: u32,
}

/// Fixed 8-entry polymorphic inline cache table.
#[derive(Clone, Debug)]
pub struct PicTable {
    pub len: u8,
    pub entries: [PicEntry; 8],
}

impl Default for PicTable {
    fn default() -> Self {
        Self {
            len: 0,
            entries: [PicEntry {
                shape: ShapeId::EMPTY,
                slot_or_target: 0,
                aux: 0,
            }; 8],
        }
    }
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
    pub flags: ChunkFlags,
    pub param_count: u16,
    pub length: u16,
    pub max_regs: u16,
    pub code: Vec<u32>,
    pub consts: Vec<Value>,
    pub atoms: Vec<Atom>,
    pub ics: Vec<InlineCache>,
    pub pics: Vec<PicTable>,
    pub upvalues: Vec<UpvalueDesc>,
    pub handlers: Vec<ExceptionHandler>,
    pub child_chunks: Vec<ChunkId>,
    pub spans: Vec<Span>,
    pub source_span: Span,
    /// Where the text of the function is in its script. Empty for code that the engine adds.
    pub text_span: Span,
    /// Where the body of a generator starts, after the code for its parameters. A call runs that
    /// code at once. 0 when there is none.
    pub body_start: u32,
    pub expected_slots: u8,
    pub ctor_samples: u8,
}

impl ChunkBody {
    pub(crate) fn referenced_atoms(&self) -> impl Iterator<Item = Atom> + '_ {
        core::iter::once(self.name)
            .chain(self.atoms.iter().copied())
            .chain(self.ics.iter().map(|ic| ic.atom))
    }
}

impl Default for ChunkBody {
    fn default() -> Self {
        Self {
            name: Atom::INVALID,
            flags: ChunkFlags(0),
            param_count: 0,
            length: 0,
            max_regs: 1,
            code: Vec::new(),
            consts: Vec::new(),
            atoms: Vec::new(),
            ics: Vec::new(),
            pics: Vec::new(),
            upvalues: Vec::new(),
            handlers: Vec::new(),
            child_chunks: Vec::new(),
            spans: Vec::new(),
            source_span: Span::default(),
            text_span: Span::default(),
            body_start: 0,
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
}

/// Resident or swapped storage state (illegal mixed states unrepresentable).
#[derive(Clone, Debug)]
pub enum ChunkStorage {
    Resident(Box<ChunkBody>),
    Swapped(Box<SwappedChunk>),
}

/// Arena slot holding a compiled chunk. The running frames are what protects one from eviction,
/// because counting them here would add two writes to every call.
#[derive(Clone, Debug)]
pub struct Chunk {
    pub(crate) entry: Entry,
    pub source_url: Option<String>,
    /// The script and where the text of the function is in it. It stays when the body is
    /// stored away.
    pub text: Option<(std::sync::Arc<str>, Span)>,
    pub(crate) prologue: Option<Prologue>,
    pub storage: ChunkStorage,
}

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
        Self {
            entry: Entry::default(),
            source_url: None,
            text: None,
            prologue: None,
            storage: ChunkStorage::Resident(Box::new(body)),
        }
    }

    /// Returns a shared reference if the chunk is resident.
    #[inline]
    pub fn as_resident(&self) -> Option<&ChunkBody> {
        match &self.storage {
            ChunkStorage::Resident(body) => Some(body),
            ChunkStorage::Swapped(_) => None,
        }
    }

    /// Returns a mutable reference if the chunk is resident.
    #[inline]
    pub fn as_resident_mut(&mut self) -> Option<&mut ChunkBody> {
        match &mut self.storage {
            ChunkStorage::Resident(body) => Some(body),
            ChunkStorage::Swapped(_) => None,
        }
    }

    /// Returns the compiled function name, also while the chunk is evicted.
    /// `referenced_atoms` puts it first in the atoms an eviction keeps.
    pub(crate) fn name(&self) -> Atom {
        match &self.storage {
            ChunkStorage::Resident(body) => body.name,
            ChunkStorage::Swapped(meta) => meta.atoms.first().copied().unwrap_or(Atom::INVALID),
        }
    }
}

/// Owned arena of compiled chunks indexed by 1-based `ChunkId`.
#[derive(Clone, Debug, Default)]
pub struct ChunkArena {
    chunks: Vec<Chunk>,
    builtin_len: usize,
    /// Engine code compiled after page code: first index and end of each run of chunks.
    late_builtins: Vec<(usize, usize)>,
}

impl ChunkArena {
    /// Creates an empty chunk arena.
    pub fn new() -> Self {
        Self {
            chunks: Vec::new(),
            builtin_len: 0,
            late_builtins: Vec::new(),
        }
    }

    /// Inserts a resident `ChunkBody` and returns its `ChunkId`.
    pub fn push(&mut self, body: ChunkBody) -> ChunkId {
        let id = ChunkId(
            core::num::NonZeroU32::new((self.chunks.len() as u32) + 1)
                .expect("chunk arena overflow"),
        );
        self.chunks.push(Chunk::resident(body));
        id
    }

    /// Drops the chunks added since there were `len`.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.chunks.truncate(len);
    }

    /// Marks every chunk compiled so far as engine code. Builtins written in JS
    /// must not show their helper functions in the page's stack traces.
    pub(crate) fn mark_builtins(&mut self) {
        self.builtin_len = self.chunks.len();
    }

    /// Marks the chunks added since there were `first` as engine code.
    pub(crate) fn mark_late_builtins(&mut self, first: usize) {
        self.late_builtins.push((first, self.chunks.len()));
    }

    pub(crate) fn is_builtin(&self, id: ChunkId) -> bool {
        let number = id.0.get() as usize;
        number <= self.builtin_len
            || self
                .late_builtins
                .iter()
                .any(|&(first, end)| number > first && number <= end)
    }

    /// Replaces a stub chunk in place with the newly compiled root popped from the end.
    pub(crate) fn replace_lazy_chunk(&mut self, target: ChunkId, root: ChunkId) -> bool {
        if target == root {
            if let Some(body) = self.get_mut(target).and_then(|c| c.as_resident_mut()) {
                body.flags.0 |= ChunkFlags::HAS_RUN;
            }
            return true;
        }
        let Some(last) = self.chunks.pop() else {
            return false;
        };
        let Some(raw) = core::num::NonZeroU32::new(self.chunks.len() as u32 + 1) else {
            self.chunks.push(last);
            return false;
        };
        let last_id = ChunkId::new(raw);
        if last_id != root {
            self.chunks.push(last);
            return false;
        }
        let mut storage = last.storage;
        if let ChunkStorage::Resident(body) = &mut storage {
            body.flags.0 |= ChunkFlags::HAS_RUN;
        }
        let Some(slot) = self.get_mut(target) else {
            return false;
        };
        slot.storage = storage;
        // The stub had fewer registers. Whatever a call wants to know is worked out again.
        slot.entry = Entry::default();
        true
    }

    /// Assigns `url` to every chunk pushed at or after 0-based index `first`.
    pub fn set_source_url(&mut self, first: usize, url: &str) {
        for chunk in self.chunks.iter_mut().skip(first) {
            chunk.source_url = Some(url.to_owned());
        }
    }

    /// Returns a shared reference to `id`.
    #[inline]
    pub fn get(&self, id: ChunkId) -> Option<&Chunk> {
        self.chunks.get((id.0.get() - 1) as usize)
    }

    /// Returns a mutable reference to `id`.
    #[inline]
    pub fn get_mut(&mut self, id: ChunkId) -> Option<&mut Chunk> {
        self.chunks.get_mut((id.0.get() - 1) as usize)
    }

    /// Returns the total number of chunks.
    #[inline]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// Returns `true` when empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub(crate) fn resident_mut(&mut self) -> impl Iterator<Item = &mut ChunkBody> {
        self.chunks.iter_mut().filter_map(Chunk::as_resident_mut)
    }

    pub(crate) fn visit_constants(&self, visit: &mut impl FnMut(Value)) {
        for chunk in &self.chunks {
            let values: &[Value] = match &chunk.storage {
                ChunkStorage::Resident(body) => &body.consts,
                ChunkStorage::Swapped(meta) => &meta.roots,
            };
            for &value in values {
                visit(value);
            }
        }
    }

    pub(crate) fn visit_atoms(&self, mut visit: impl FnMut(Atom)) {
        for chunk in &self.chunks {
            match &chunk.storage {
                ChunkStorage::Resident(body) => body.referenced_atoms().for_each(&mut visit),
                ChunkStorage::Swapped(meta) => meta.atoms.iter().copied().for_each(&mut visit),
            }
        }
    }

    /// Aggregates resident bytecode and metadata counters across all chunks.
    pub fn code_stats(&self) -> (usize, usize, usize, usize, usize, usize, usize, usize) {
        let mut blocks_run = 0usize;
        let mut source_bytes = 0usize;
        let mut packed_bytes = 0usize;
        let mut expanded_bytes = 0usize;
        let mut ic_bytes = 0usize;
        let mut source_map_bytes = 0usize;
        let mut other_bytes = 0usize;
        for chunk in &self.chunks {
            let body = match &chunk.storage {
                ChunkStorage::Resident(body) => body,
                ChunkStorage::Swapped(meta) => {
                    other_bytes += core::mem::size_of::<SwappedChunk>()
                        + core::mem::size_of_val(&*meta.roots)
                        + core::mem::size_of_val(&*meta.atoms);
                    continue;
                }
            };
            let code_bytes = body.code.len() * core::mem::size_of::<u32>();
            if body.flags.has(ChunkFlags::HAS_RUN) {
                blocks_run += 1;
                expanded_bytes += code_bytes;
            } else {
                packed_bytes += code_bytes;
            }
            if body.source_span.end != u32::MAX {
                source_bytes +=
                    body.source_span.end.saturating_sub(body.source_span.start) as usize;
            }
            ic_bytes += body.ics.len() * core::mem::size_of::<InlineCache>();
            source_map_bytes += body.spans.len() * core::mem::size_of::<Span>();
            other_bytes += body.consts.len() * core::mem::size_of::<Value>()
                + body.atoms.len() * core::mem::size_of::<Atom>()
                + body.upvalues.len() * core::mem::size_of::<UpvalueDesc>()
                + body.handlers.len() * core::mem::size_of::<ExceptionHandler>()
                + body.child_chunks.len() * core::mem::size_of::<ChunkId>();
        }
        (
            self.chunks.len(),
            blocks_run,
            source_bytes,
            packed_bytes,
            expanded_bytes,
            ic_bytes,
            source_map_bytes,
            other_bytes,
        )
    }
}
