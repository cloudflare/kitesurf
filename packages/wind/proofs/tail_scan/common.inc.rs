// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::sync::atomic::{AtomicU8, Ordering};
use smallvec::SmallVec;
use std::string::String;

use crate::atom::Atom;
use crate::compiler::bytecode::{
    CALL_ITER_NEXT, ChunkBody, ChunkCold, ChunkFlags, ClassDef, ClassMember, ClassMemberKind,
    ConstArray, ExtOp, ITER_STEP_SKIP_DONE, IcKind, InlineCache, METHOD_LEN, Opcode, PicEntry,
    PicTable, RETURN_UNDEFINED, SCOPE_FROM_CLOSURE, decode_a, decode_b, decode_bx, decode_c,
    decode_op, encode_abc, encode_abx,
};
use crate::value::{ChunkId, ShapeId, Value};

macro_rules! with_op {
    ($word:expr, $op:expr) => {
        (($word) & !0xFF) | ((($op) as u8) as u32)
    };
}

macro_rules! with_ext_op {
    ($word:expr, $ext_op:expr) => {
        (($word) & !0xFFFF) | ((Opcode::Ext as u8) as u32) | (((($ext_op) as u8) as u32) << 8)
    };
}

fn no_mark(_pc: usize) {}

fn ret_undef() -> u32 {
    with_op!(
        encode_abx(Opcode::Return, 0, RETURN_UNDEFINED),
        Opcode::Return
    )
}

fn symbolic_child_chunks(len: u8) -> Vec<ChunkId> {
    let id = ChunkId(core::num::NonZeroU32::MIN);
    match len {
        0 => Vec::new(),
        1 => vec![id],
        2 => vec![id, id],
        3 => vec![id, id, id],
        _ => vec![id, id, id, id],
    }
}

fn symbolic_const_arrays(len: u8) -> Box<[ConstArray]> {
    let item = || ConstArray::I32(Box::new([]));
    match len {
        0 => Box::new([]),
        1 => Box::new([item()]),
        2 => Box::new([item(), item()]),
        3 => Box::new([item(), item(), item()]),
        _ => Box::new([item(), item(), item(), item()]),
    }
}

fn empty_class_def() -> ClassDef {
    ClassDef {
        ctor_child: 0,
        ctor_length: 0,
        name_const: u16::MAX,
        fields_child: u16::MAX,
        flags: 0,
        proto_members: Box::default(),
        static_members: Box::default(),
        proto_shape: ShapeId::EMPTY,
        ctor_shape: ShapeId::EMPTY,
    }
}

fn symbolic_class_defs(len: u8) -> Box<[ClassDef]> {
    let def = || empty_class_def();
    match len {
        0 => Box::new([]),
        1 => Box::new([def()]),
        2 => Box::new([def(), def()]),
        3 => Box::new([def(), def(), def()]),
        _ => Box::new([def(), def(), def(), def()]),
    }
}

fn build_ext_body(op: ExtOp) -> (u32, u32, u16, ChunkBody) {
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let hdr = with_ext_op!(encode_abx(Opcode::Ext, op as u8, arg0), op);
    let body = ChunkBody {
        max_regs,
        code: Box::new([hdr, payload, with_op!(ret_undef(), Opcode::Return)]),
        ..ChunkBody::default()
    };
    (hdr, payload, max_regs, body)
}

static INVALID_MODE: AtomicU8 = AtomicU8::new(0);
static INVALID_STEP: AtomicU8 = AtomicU8::new(0);
static EXT_OR_RET_MODE: AtomicU8 = AtomicU8::new(0);
static EXT_OR_RET_STEP: AtomicU8 = AtomicU8::new(0);
static EXT_MOV_RET_STEP: AtomicU8 = AtomicU8::new(0);
static SCAN_MODE: AtomicU8 = AtomicU8::new(0);
static SCAN_STEP: AtomicU8 = AtomicU8::new(0);
static EXT_SCAN_MODE: AtomicU8 = AtomicU8::new(0);
static CALL_ITER_MODE: AtomicU8 = AtomicU8::new(0);
static CALL_ITER_STEP: AtomicU8 = AtomicU8::new(0);
static EXT_ITER_MODE: AtomicU8 = AtomicU8::new(0);

macro_rules! stub_op {
    ($byte:expr, $op:expr) => {{
        kani::assert($byte == $op as u8, "opcode byte mismatch");
        $op
    }};
}

macro_rules! stub_invalid_op {
    ($byte:expr) => {{
        kani::assert(
            $byte == Opcode::Invalid as u8 || usize::from($byte) >= Opcode::COUNT,
            "opcode byte mismatch",
        );
        Opcode::Invalid
    }};
}

fn stub_verify_switch(
    _body: &ChunkBody,
    _pc: usize,
    _slots: usize,
    _jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_switch reached unexpectedly");
    Err(crate::parser::PError::stub())
}

fn stub_verify_const_arrays(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_const_arrays reached unexpectedly");
    Err(crate::parser::PError::stub())
}

fn stub_verify_class_defs(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_class_defs reached unexpectedly");
    Err(crate::parser::PError::stub())
}

fn stub_verify_chunk_large(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_chunk_large reached unexpectedly");
    Err(crate::parser::PError::stub())
}

fn stub_is_strict_key(_constant: Value) -> bool {
    kani::assert(false, "is_strict_key reached unexpectedly");
    false
}

fn stub_verify_ext_unreachable(
    _body: &ChunkBody,
    _word: u32,
    _payload: u32,
    _pc: usize,
    _jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_ext reached unexpectedly");
    Err(crate::parser::PError::stub())
}

fn stub_verify_ext_ok(
    _body: &ChunkBody,
    _word: u32,
    _payload: u32,
    _pc: usize,
    _jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    Ok(())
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

fn stub_string_with_capacity(_capacity: usize) -> String {
    String::new()
}

fn stub_string_push_str(_s: &mut String, _string: &str) {}

fn stub_string_push(_s: &mut String, _ch: char) {}

fn stub_from_u8_invalid_or_ret(byte: u8) -> Opcode {
    const _: () = {
        assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
        assert!(Opcode::from_u8(Opcode::Invalid as u8) as u8 == Opcode::Invalid as u8);
        let mut raw = Opcode::COUNT;
        while raw <= u8::MAX as usize {
            assert!(Opcode::from_u8(raw as u8) as u8 == Opcode::Invalid as u8);
            raw += 1;
        }
    };
    let mode = INVALID_MODE.load(Ordering::Relaxed);
    let step = INVALID_STEP.fetch_add(1, Ordering::Relaxed);
    if mode == 0 {
        stub_invalid_op!(byte)
    } else if mode == 1 {
        if step < 2 {
            stub_invalid_op!(byte)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if step == 0 || step >= 3 {
        stub_op!(byte, Opcode::Return)
    } else {
        stub_invalid_op!(byte)
    }
}

fn stub_from_u8_ext_or_ret(byte: u8) -> Opcode {
    const _: () = {
        assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
        assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
    };
    let mode = EXT_OR_RET_MODE.load(Ordering::Relaxed);
    let step = EXT_OR_RET_STEP.fetch_add(1, Ordering::Relaxed);
    if mode == 0 {
        if step < 2 {
            stub_op!(byte, Opcode::Ext)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 1 {
        stub_op!(byte, Opcode::Ext)
    } else if step < 4 {
        stub_op!(byte, Opcode::Ext)
    } else {
        stub_op!(byte, Opcode::Return)
    }
}

fn stub_from_u8_ext_mov_ret(byte: u8) -> Opcode {
    const _: () = {
        assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
        assert!(Opcode::from_u8(Opcode::Mov as u8) as u8 == Opcode::Mov as u8);
        assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
    };
    let step = EXT_MOV_RET_STEP.fetch_add(1, Ordering::Relaxed);
    if step < 2 {
        stub_op!(byte, Opcode::Ext)
    } else if step == 2 {
        stub_op!(byte, Opcode::Mov)
    } else {
        stub_op!(byte, Opcode::Return)
    }
}

fn stub_from_u8_scan(byte: u8) -> Opcode {
    const _: () = {
        assert!(Opcode::from_u8(Opcode::KeepArguments as u8) as u8 == Opcode::KeepArguments as u8);
        assert!(
            Opcode::from_u8(Opcode::ApplyArguments as u8) as u8 == Opcode::ApplyArguments as u8
        );
        assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
        assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
    };
    let mode = SCAN_MODE.load(Ordering::Relaxed);
    let step = SCAN_STEP.fetch_add(1, Ordering::Relaxed);
    if mode == 0 {
        stub_op!(byte, Opcode::Return)
    } else if mode == 1 {
        if step < 1 {
            stub_op!(byte, Opcode::KeepArguments)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 2 {
        if step < 2 {
            stub_op!(byte, Opcode::ApplyArguments)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 3 {
        if step < 2 {
            stub_op!(byte, Opcode::Ext)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 4 {
        stub_op!(byte, Opcode::Ext)
    } else if step < 2 {
        stub_op!(byte, Opcode::KeepArguments)
    } else {
        stub_op!(byte, Opcode::Return)
    }
}

fn stub_from_u8_call_iter_next(byte: u8) -> Opcode {
    const _: () = {
        assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
        assert!(Opcode::from_u8(Opcode::Mov as u8) as u8 == Opcode::Mov as u8);
        assert!(Opcode::from_u8(Opcode::LoadPrim as u8) as u8 == Opcode::LoadPrim as u8);
        assert!(Opcode::from_u8(Opcode::Call as u8) as u8 == Opcode::Call as u8);
        assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
    };
    let mode = CALL_ITER_MODE.load(Ordering::Relaxed);
    let step = CALL_ITER_STEP.fetch_add(1, Ordering::Relaxed);
    if mode < 4 {
        if step < 2 {
            stub_op!(byte, Opcode::Ext)
        } else if step == 2 || step == 5 {
            if mode == 0 || mode == 1 {
                stub_op!(byte, Opcode::Mov)
            } else {
                stub_op!(byte, Opcode::LoadPrim)
            }
        } else if step == 3 || step == 6 {
            if mode == 0 || mode == 2 {
                stub_op!(byte, Opcode::Mov)
            } else {
                stub_op!(byte, Opcode::LoadPrim)
            }
        } else if step == 4 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode < 8 {
        if step < 2 {
            stub_op!(byte, Opcode::Mov)
        } else if step == 2 {
            if mode == 4 || mode == 5 {
                stub_op!(byte, Opcode::Mov)
            } else {
                stub_op!(byte, Opcode::LoadPrim)
            }
        } else if step == 3 {
            if mode == 4 || mode == 6 {
                stub_op!(byte, Opcode::Mov)
            } else {
                stub_op!(byte, Opcode::LoadPrim)
            }
        } else if step == 4 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 8 {
        if step == 0 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 9 {
        if step == 0 {
            stub_op!(byte, Opcode::Mov)
        } else if step == 1 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 10 {
        if step < 2 {
            stub_op!(byte, Opcode::Mov)
        } else if step == 2 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 11 {
        if step < 2 {
            stub_op!(byte, Opcode::Ext)
        } else if step == 2 {
            stub_op!(byte, Opcode::Mov)
        } else if step == 3 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if mode == 12 {
        if step < 2 {
            stub_op!(byte, Opcode::Ext)
        } else if step == 2 {
            stub_op!(byte, Opcode::LoadPrim)
        } else if step < 5 {
            stub_op!(byte, Opcode::Mov)
        } else if step == 5 {
            stub_op!(byte, Opcode::Call)
        } else {
            stub_op!(byte, Opcode::Return)
        }
    } else if step == 0 {
        stub_op!(byte, Opcode::Ext)
    } else if step < 3 {
        stub_op!(byte, Opcode::Mov)
    } else {
        stub_op!(byte, Opcode::Return)
    }
}

fn stub_decode_a_iter_valid(word: u32) -> u8 {
    let actual = (word >> 8) as u8;
    if CALL_ITER_STEP.load(Ordering::Relaxed) == 2 {
        kani::assert(actual == ExtOp::IterStep as u8, "IterStep sub-op mismatch");
        ExtOp::IterStep as u8
    } else {
        actual
    }
}

fn stub_decode_c_iter_valid(word: u32) -> u8 {
    let actual = (word >> 24) as u8;
    if CALL_ITER_STEP.load(Ordering::Relaxed) == 5 {
        kani::assert(actual == CALL_ITER_NEXT, "Call c byte mismatch");
        CALL_ITER_NEXT
    } else {
        actual
    }
}

macro_rules! define_ext_op_stub {
    ($fn_name:ident, $ext_op:expr) => {
        fn $fn_name(raw: u8) -> Option<ExtOp> {
            const _: () = assert!(matches!(
                ExtOp::from_byte($ext_op as u8),
                Some(op) if op as u16 == $ext_op as u16
            ));
            kani::assert(raw == $ext_op as u8, "ExtOp byte mismatch");
            Some($ext_op)
        }
    };
}

define_ext_op_stub!(stub_ext_op_throw, ExtOp::Throw);
define_ext_op_stub!(stub_ext_op_iter_step, ExtOp::IterStep);
define_ext_op_stub!(stub_ext_op_new_closure, ExtOp::NewClosure);
define_ext_op_stub!(stub_ext_op_new_const_array, ExtOp::NewConstArray);
define_ext_op_stub!(stub_ext_op_define_class, ExtOp::DefineClass);

fn stub_ext_op_scan(raw: u8) -> Option<ExtOp> {
    const _: () = {
        assert!(matches!(
            ExtOp::from_byte(ExtOp::Await as u8),
            Some(op) if op as u16 == ExtOp::Await as u16
        ));
        assert!(matches!(
            ExtOp::from_byte(ExtOp::GetNewTarget as u8),
            Some(op) if op as u16 == ExtOp::GetNewTarget as u16
        ));
        assert!(matches!(
            ExtOp::from_byte(ExtOp::CallDirectEval as u8),
            Some(op) if op as u16 == ExtOp::CallDirectEval as u16
        ));
        assert!(matches!(
            ExtOp::from_byte(ExtOp::Throw as u8),
            Some(op) if op as u16 == ExtOp::Throw as u16
        ));
    };
    let mode = EXT_SCAN_MODE.load(Ordering::Relaxed);
    if mode == 0 {
        kani::assert(raw == ExtOp::Await as u8, "ExtOp byte mismatch");
        Some(ExtOp::Await)
    } else if mode == 1 {
        kani::assert(raw == ExtOp::GetNewTarget as u8, "ExtOp byte mismatch");
        Some(ExtOp::GetNewTarget)
    } else if mode == 2 {
        kani::assert(raw == ExtOp::CallDirectEval as u8, "ExtOp byte mismatch");
        Some(ExtOp::CallDirectEval)
    } else {
        kani::assert(raw == ExtOp::Throw as u8, "ExtOp byte mismatch");
        Some(ExtOp::Throw)
    }
}

fn stub_ext_op_iter_or_nop(raw: u8) -> Option<ExtOp> {
    const _: () = {
        assert!(matches!(
            ExtOp::from_byte(ExtOp::IterStep as u8),
            Some(op) if op as u16 == ExtOp::IterStep as u16
        ));
        assert!(matches!(
            ExtOp::from_byte(ExtOp::Nop as u8),
            Some(op) if op as u16 == ExtOp::Nop as u16
        ));
    };
    if EXT_ITER_MODE.load(Ordering::Relaxed) == 0 {
        kani::assert(raw == ExtOp::IterStep as u8, "ExtOp byte mismatch");
        Some(ExtOp::IterStep)
    } else {
        kani::assert(raw == ExtOp::Nop as u8, "ExtOp byte mismatch");
        Some(ExtOp::Nop)
    }
}

fn assert_pic_entry_bounds(raw_kind: u8, meta: u32, slot: u32) {
    match raw_kind {
        0 => assert!(meta == 0, "Uninitialized pic metadata must be zero"),
        1 => assert!(meta <= 1 && slot <= 0x7FFF, "OwnInline pic bounds"),
        2 => assert!(
            meta <= 1 && (slot & !(1 << 31)) <= u32::from(u16::MAX),
            "OwnOverflow pic bounds"
        ),
        3 | 14 => assert!(
            meta <= u32::from(u16::MAX),
            "ProtoConst or TransitionOverflow metadata out of range"
        ),
        4 => assert!(meta <= 0xFF, "TransitionInline metadata out of range"),
        5 | 6 | 10 => assert!(
            meta == 0 && slot == 0,
            "length or dictionary pic fields must be zero"
        ),
        12 => assert!(meta <= 1, "Accessor metadata out of range"),
        13 => assert!(
            meta <= 2 && slot == 0,
            "TypedLength pic metadata or slot out of range"
        ),
        18 => assert!(
            meta <= 1 && slot <= u32::from(u16::MAX),
            "OwnAccessor pic bounds"
        ),
        19 => assert!(
            meta == 0 && slot < METHOD_LEN as u32,
            "ProtoMethod pic bounds"
        ),
        _ => assert!(false, "unknown PIC kind"),
    }
}

fn assert_valid_pic_table(table: &PicTable) {
    let len = table.len();
    for index in 0..len {
        let shape_aux = table.shape_aux[index];
        let slot = table.slot_or_target[index];
        assert!(
            shape_aux != PicEntry::EMPTY_SHAPE_AUX,
            "pic entry must be non-empty"
        );
        let aux = (shape_aux >> 32) as u32;
        let raw_kind = (aux & 0xFF) as u8;
        let meta = aux >> 8;
        let allowed = matches!(
            raw_kind,
            0 | 1 | 2 | 3 | 4 | 5 | 6 | 10 | 12 | 13 | 14 | 18 | 19
        );
        assert!(allowed, "PIC kind must be one of the allowed variants");
        assert!(
            IcKind::from_raw(raw_kind) as u8 == raw_kind,
            "PIC kind must round-trip through IcKind::from_raw"
        );
        assert_pic_entry_bounds(raw_kind, meta, slot);
    }
    for index in len..table.shape_aux.len() {
        assert!(
            table.shape_aux[index] == PicEntry::EMPTY_SHAPE_AUX,
            "trailing pic entry must be empty"
        );
        assert!(
            table.slot_or_target[index] == 0,
            "empty pic sentinel must have zero slot or target"
        );
    }
}
