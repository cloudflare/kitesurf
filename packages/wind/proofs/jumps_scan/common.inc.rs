// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::string::String;

use crate::atom::Atom;
use crate::compiler::bytecode::decode;
use crate::compiler::bytecode::{
    BinaryConstOp, Checkpoint, ChunkBody, ChunkCold, CompareTest, ExtOp, JUMP_WHEN_TRUE, Opcode,
    PRIM_NULLISH, PRIM_STRICT_NULLISH, PRIM_TYPE, PRIM_TYPE_LAST, PicTable, RETURN_UNDEFINED,
    SCOPE_FROM_CLOSURE, SpanTable, TYPEOF_SWITCH_TABLE, YIELD_RETURN_PATH, decode_imm8, decode_op,
    decode_sbx, decode_sjx, encode_abc, encode_abx, encode_sjx,
};
use crate::compiler::case_table::strict_key;
use crate::value::Value;

// Every caller in verify.rs and const_arrays.rs propagates Err straight out of verification.
// Aborting here equals assuming verify_chunk is ok and keeps dead Err states out of symex.
fn stub_reg_oob_error(_regs: &[u8], _max_regs: u16) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn stub_window_oob_error(_base: u8, _count: u16) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn stub_index_oob_error(_idx: u32, _what: &str) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn stub_invalid(_message: impl Into<String>) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn stub_jump_error(_pc: usize, _target: i64, _non_boundary: bool) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn stub_handler_error(_index: usize, _suffix: &str) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn stub_switch_table_error(_pc: usize) -> super::JsError {
    kani::assume(false);
    crate::parser::PError::stub()
}

fn no_digits(_out: &mut String, _n: u64) {}

fn stub_string_with_capacity(_capacity: usize) -> String {
    String::new()
}

fn stub_string_push_str(_s: &mut String, _string: &str) {}

fn stub_string_push(_s: &mut String, _ch: char) {}

fn stub_is_strict_key(_constant: Value) -> bool {
    kani::assert(false, "is_strict_key reached in non-strict proof");
    false
}

fn stub_verify_const_arrays(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_const_arrays reached for jump proof");
    Err(crate::parser::PError::stub())
}

fn stub_verify_class_defs(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_class_defs reached for jump proof");
    Err(crate::parser::PError::stub())
}

fn stub_verify_switch(
    _body: &ChunkBody,
    _pc: usize,
    _slots: usize,
    _jumps_list: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_switch reached for non-Switch proof");
    Err(crate::parser::PError::stub())
}

fn stub_verify_instruction_slow(
    _body: &ChunkBody,
    _pc: usize,
    _word: u32,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
    _scan_bits: &mut u8,
    _last_iter_step: &mut usize,
) -> Result<usize, super::JsError> {
    kani::assert(false, "verify_instruction_slow reached for fast jump proof");
    Err(crate::parser::PError::stub())
}

fn stub_verify_chunk_large(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_chunk_large reached for jump proof");
    Err(crate::parser::PError::stub())
}

fn stub_verify_ext(
    _body: &ChunkBody,
    _word: u32,
    _payload: u32,
    _pc: usize,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_ext reached for non-Ext proof");
    Err(crate::parser::PError::stub())
}

// Pure bit predicate avoids IEEE-754 f64 SAT blowup while checking every switch case slot.
// Because consts are symbolic, skipping any slot in first..first+slots breaks the assertion.
fn stub_switch_is_strict_key(constant: Value) -> bool {
    constant.to_bits() & 1 == 0
}

fn stub_verify_pic_table(_table: &PicTable) -> Result<(), &'static str> {
    kani::assert(false, "verify_pic_table reached for jump proof");
    Err("unreachable")
}

fn stub_verify_indexed(spans: &SpanTable, index: &[Checkpoint]) -> Result<(), &'static str> {
    kani::assert(
        spans.is_empty() && index.is_empty(),
        "verify_indexed stub only handles empty spans",
    );
    Ok(())
}

fn make_vec3<T>(len: u8, mut make: impl FnMut() -> T) -> Vec<T> {
    kani::assume(len <= 3);
    match len {
        0 => Vec::new(),
        1 => (Box::new([make()]) as Box<[T]>).into_vec(),
        2 => (Box::new([make(), make()]) as Box<[T]>).into_vec(),
        _ => (Box::new([make(), make(), make()]) as Box<[T]>).into_vec(),
    }
}

fn make_vec4<T>(len: u8, mut make: impl FnMut() -> T) -> Vec<T> {
    kani::assume(len <= 4);
    match len {
        0 => Vec::new(),
        1 => (Box::new([make()]) as Box<[T]>).into_vec(),
        2 => (Box::new([make(), make()]) as Box<[T]>).into_vec(),
        3 => (Box::new([make(), make(), make()]) as Box<[T]>).into_vec(),
        _ => (Box::new([make(), make(), make(), make()]) as Box<[T]>).into_vec(),
    }
}

fn ret_word() -> u32 {
    encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)
}

fn ext_nop_word() -> u32 {
    encode_abx(Opcode::Ext, ExtOp::Nop as u8, 0)
}

fn load_smi_word() -> u32 {
    encode_abx(Opcode::LoadSmi, 0, 0)
}

fn binary_const_word() -> u32 {
    encode_abc(Opcode::BinaryConst, 0, 0, BinaryConstOp::Add as u8)
}

fn build_1w_jump_body(word: u32, max_regs: u16) -> ChunkBody {
    ChunkBody {
        max_regs,
        code: Box::new([binary_const_word(), 0, word, ret_word()]),
        consts: vec![Value::UNDEFINED],
        ..ChunkBody::default()
    }
}

fn build_2w_jump_body(hdr: u32, payload: u32, max_regs: u16) -> ChunkBody {
    ChunkBody {
        max_regs,
        code: Box::new([ext_nop_word(), 0, hdr, payload, load_smi_word(), ret_word()]),
        ..ChunkBody::default()
    }
}

fn assert_1w_jump_boundary(target: i64) {
    assert!(
        (0..4).contains(&target) && target != 1,
        "1-word jump landed out of bounds or off-boundary"
    );
}

fn assert_2w_jump_boundary(target: i64) {
    assert!(
        (0..6).contains(&target) && target != 1 && target != 3,
        "2-word jump landed out of bounds or off-boundary"
    );
}

// Build instruction words via from_le_bytes so byte 0 stays concrete during CBMC symex.
// Compile-time checks below keep these layouts identical to bytecode/layout.rs encoders.
fn word_abc(op: Opcode, a: u8, b: u8, c: u8) -> u32 {
    u32::from_le_bytes([op as u8, a, b, c])
}

fn word_abci(op: Opcode, a: u8, b: u8, imm: i8) -> u32 {
    u32::from_le_bytes([op as u8, a, b, imm as u8])
}

fn word_abx(op: Opcode, a: u8, bx: u16) -> u32 {
    let [lo, hi] = bx.to_le_bytes();
    u32::from_le_bytes([op as u8, a, lo, hi])
}

fn word_sjx(op: Opcode, d0: u8, d1: u8, d2: u8) -> u32 {
    u32::from_le_bytes([op as u8, d0, d1, d2])
}

const _: () = {
    assert!(
        u32::from_le_bytes([Opcode::Switch as u8, 0x12, 0x34, 0x56])
            == encode_abx(Opcode::Switch, 0x12, 0x5634)
    );
    assert!(
        u32::from_le_bytes([Opcode::Jmp as u8, 0xFE, 0xFF, 0xFF]) == encode_sjx(Opcode::Jmp, -2)
    );
};

// Byte-asserting stubs let CBMC prune dead decoder arms while validating every opcode byte.
// Const assertions tie each stubbed variant directly to Opcode::from_u8 and ExtOp::from_byte.
macro_rules! define_fast_opcode_stub {
    ($name:ident, $op:expr) => {
        const _: () = assert!(Opcode::from_u8(($op) as u8) as u8 == ($op) as u8);
        fn $name(byte: u8) -> Opcode {
            if byte == ($op) as u8 {
                $op
            } else if byte == Opcode::BinaryConst as u8 {
                Opcode::BinaryConst
            } else {
                kani::assert(byte == Opcode::Return as u8, "fast opcode stub mismatch");
                Opcode::Return
            }
        }
    };
}

fn stub_opcode_switch(byte: u8) -> Opcode {
    if byte == Opcode::Switch as u8 {
        Opcode::Switch
    } else {
        kani::assert(byte == Opcode::Jmp as u8, "switch opcode stub mismatch");
        Opcode::Jmp
    }
}

macro_rules! define_const_opcode_stub {
    ($name:ident, $op:expr) => {
        const _: () = assert!(Opcode::from_u8(($op) as u8) as u8 == ($op) as u8);
        fn $name(byte: u8) -> Opcode {
            kani::assert(byte == ($op) as u8, "opcode byte mismatch");
            $op
        }
    };
}

macro_rules! define_const_ext_stub {
    ($name:ident, $specific:expr) => {
        const _: () = assert!(matches!(
            ExtOp::from_byte(($specific) as u8),
            Some(op) if op as u16 == ($specific) as u16
        ));
        fn $name(raw: u8) -> Option<ExtOp> {
            kani::assert(raw == ($specific) as u8, "ext opcode byte mismatch");
            Some($specific)
        }
    };
}

const _: () =
    assert!(Opcode::from_u8(Opcode::BinaryConst as u8) as u8 == Opcode::BinaryConst as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
const _: () = assert!(Opcode::from_u8(Opcode::LoadSmi as u8) as u8 == Opcode::LoadSmi as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Switch as u8) as u8 == Opcode::Switch as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Jmp as u8) as u8 == Opcode::Jmp as u8);
const _: () = assert!(matches!(
    ExtOp::from_byte(ExtOp::Nop as u8),
    Some(op) if op as u16 == ExtOp::Nop as u16
));

define_fast_opcode_stub!(stub_opcode_jmp, Opcode::Jmp);
define_fast_opcode_stub!(stub_opcode_jmp_if_false, Opcode::JmpIfFalse);
define_fast_opcode_stub!(stub_opcode_jmp_if_true, Opcode::JmpIfTrue);
define_fast_opcode_stub!(stub_opcode_lt_jmp_false, Opcode::LtJmpFalse);
define_fast_opcode_stub!(stub_opcode_le_jmp_false, Opcode::LeJmpFalse);
define_fast_opcode_stub!(stub_opcode_eq_jmp_false, Opcode::EqJmpFalse);

define_const_opcode_stub!(const_opcode_jmp, Opcode::Jmp);
define_const_opcode_stub!(const_opcode_ext, Opcode::Ext);
define_const_opcode_stub!(const_opcode_lt_jmp_false_imm, Opcode::LtJmpFalseImm);
define_const_opcode_stub!(const_opcode_le_jmp_false_imm, Opcode::LeJmpFalseImm);
define_const_opcode_stub!(const_opcode_eq_jmp_false_imm, Opcode::EqJmpFalseImm);
define_const_opcode_stub!(const_opcode_add_int_imm_jmp, Opcode::AddIntImmJmp);
define_const_opcode_stub!(const_opcode_update_numeric_jmp, Opcode::UpdateNumericJmp);
define_const_opcode_stub!(const_opcode_step_lt_jmp, Opcode::StepLtJmp);
define_const_opcode_stub!(const_opcode_cmp_jmp, Opcode::CmpJmp);
define_const_opcode_stub!(const_opcode_cmp_imm_jmp, Opcode::CmpImmJmp);
define_const_opcode_stub!(const_opcode_cmp_prim_jmp, Opcode::CmpPrimJmp);
define_const_opcode_stub!(const_opcode_cmp_const_jmp, Opcode::CmpConstJmp);
define_const_opcode_stub!(const_opcode_instance_of_jmp, Opcode::InstanceOfJmp);

fn stub_ext_nop(raw: u8) -> Option<ExtOp> {
    kani::assert(raw == ExtOp::Nop as u8, "ext stub mismatch");
    Some(ExtOp::Nop)
}

define_const_ext_stub!(const_ext_jmp_if_nullish, ExtOp::JmpIfNullish);
define_const_ext_stub!(const_ext_jmp_if_not_nullish, ExtOp::JmpIfNotNullish);
define_const_ext_stub!(const_ext_find_scope, ExtOp::FindScope);
define_const_ext_stub!(const_ext_yield, ExtOp::Yield);
define_const_ext_stub!(const_ext_yield_star, ExtOp::YieldStar);
define_const_ext_stub!(const_ext_for_in_next, ExtOp::ForInNext);
define_const_ext_stub!(const_ext_iter_open, ExtOp::IterOpen);
define_const_ext_stub!(const_ext_iter_skip_close, ExtOp::IterSkipClose);
define_const_ext_stub!(const_ext_iter_step_pair, ExtOp::IterStepPair);
define_const_ext_stub!(const_ext_async_iter_open, ExtOp::AsyncIterOpen);
define_const_ext_stub!(const_ext_async_iter_step, ExtOp::AsyncIterStep);
define_const_ext_stub!(const_ext_unpack_array, ExtOp::UnpackArray);

macro_rules! jump_harness {
    (
        $unwind:literal,
        $op_stub:ident,
        $ext_stub:ident,
        $(extra_stub($from:path => $to:path),)*
        fn $name:ident() $body:block
    ) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::$op_stub
        )]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            crate::compiler::verify::proof::$ext_stub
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
            super::const_arrays::verify_pic_table,
            crate::compiler::verify::proof::stub_verify_pic_table
        )]
        #[kani::stub(
            super::verify_chunk_large,
            crate::compiler::verify::proof::stub_verify_chunk_large
        )]
        #[kani::stub(
            crate::compiler::bytecode::SpanTable::verify_indexed,
            crate::compiler::verify::proof::stub_verify_indexed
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
        #[kani::stub(
            String::with_capacity,
            crate::compiler::verify::proof::stub_string_with_capacity
        )]
        #[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
        #[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
        #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
        $(#[kani::stub($from, $to)])*
        fn $name() $body
    };
}

macro_rules! fast_jump_proof {
    ($unwind:literal, $op_stub:ident, fn $name:ident() $body:block) => {
        jump_harness!(
            $unwind,
            $op_stub,
            stub_ext_nop,
            extra_stub(
                super::verify_instruction_slow =>
                crate::compiler::verify::proof::stub_verify_instruction_slow
            ),
            extra_stub(
                super::const_arrays::verify_switch =>
                crate::compiler::verify::proof::stub_verify_switch
            ),
            extra_stub(
                super::const_arrays::is_strict_key =>
                crate::compiler::verify::proof::stub_is_strict_key
            ),
            fn $name() $body
        );
    };
}

macro_rules! jump_proof {
    ($unwind:literal, $op_stub:ident, $ext_stub:ident, fn $name:ident() $body:block) => {
        jump_harness!(
            $unwind,
            $op_stub,
            $ext_stub,
            extra_stub(
                super::const_arrays::verify_switch =>
                crate::compiler::verify::proof::stub_verify_switch
            ),
            extra_stub(
                super::const_arrays::is_strict_key =>
                crate::compiler::verify::proof::stub_is_strict_key
            ),
            fn $name() $body
        );
    };
}

macro_rules! strict_jump_proof {
    ($unwind:literal, $op_stub:ident, $ext_stub:ident, fn $name:ident() $body:block) => {
        jump_harness!(
            $unwind,
            $op_stub,
            $ext_stub,
            extra_stub(
                super::const_arrays::verify_switch =>
                crate::compiler::verify::proof::stub_verify_switch
            ),
            fn $name() $body
        );
    };
}

macro_rules! switch_const_proof {
    ($unwind:literal, fn $name:ident() $body:block) => {
        jump_harness!(
            $unwind,
            stub_opcode_switch,
            stub_ext_nop,
            extra_stub(super::verify_ext => crate::compiler::verify::proof::stub_verify_ext),
            extra_stub(
                super::const_arrays::is_strict_key =>
                crate::compiler::verify::proof::stub_switch_is_strict_key
            ),
            extra_stub(
                super::const_arrays::switch_table_error =>
                crate::compiler::verify::proof::stub_switch_table_error
            ),
            fn $name() $body
        );
    };
}

macro_rules! switch_typeof_proof {
    ($unwind:literal, fn $name:ident() $body:block) => {
        jump_harness!(
            $unwind,
            stub_opcode_switch,
            stub_ext_nop,
            extra_stub(super::verify_ext => crate::compiler::verify::proof::stub_verify_ext),
            extra_stub(
                super::const_arrays::is_strict_key =>
                crate::compiler::verify::proof::stub_is_strict_key
            ),
            extra_stub(
                super::const_arrays::switch_table_error =>
                crate::compiler::verify::proof::stub_switch_table_error
            ),
            fn $name() $body
        );
    };
}
