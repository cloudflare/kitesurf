// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::string::String;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::atom::Atom;
use crate::compiler::bytecode::decode;
use crate::compiler::bytecode::{
    ChunkBody, ChunkCold, CompareTest, ExtOp, JUMP_WHEN_TRUE, Opcode, PRIM_NULLISH,
    PRIM_STRICT_NULLISH, PRIM_TYPE, PRIM_TYPE_LAST, RETURN_UNDEFINED, SCOPE_FROM_CLOSURE,
    TYPEOF_SWITCH_TABLE, YIELD_RETURN_PATH, decode_imm8, decode_op, decode_sbx, decode_sjx,
    encode_abc, encode_abci, encode_abx, encode_sjx,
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

fn stub_verify_instruction_slow(
    _body: &ChunkBody,
    _pc: usize,
    _word: u32,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<usize, super::JsError> {
    kani::assert(false, "verify_instruction_slow reached for simple proof");
    Err(crate::parser::PError::stub())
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

fn make_box2<T>(len: u8, mut make: impl FnMut() -> T) -> Box<[T]> {
    kani::assume(len <= 2);
    match len {
        0 => Box::new([]),
        1 => Box::new([make()]),
        _ => Box::new([make(), make()]),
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

fn build_1w_jump_body(word: u32, max_regs: u16) -> ChunkBody {
    ChunkBody {
        max_regs,
        code: Box::new([ext_nop_word(), 0, word, load_smi_word(), ret_word()]),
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
        (0..5).contains(&target) && target != 1,
        "1-word jump landed out of bounds or off-boundary"
    );
}

fn assert_2w_jump_boundary(target: i64) {
    assert!(
        (0..6).contains(&target) && target != 1 && target != 3,
        "2-word jump landed out of bounds or off-boundary"
    );
}

// Step-indexed decoder stubs return the concrete opcode at each decode call in order.
// The runtime byte assert keeps every accepted instruction tied to the real decoder.
macro_rules! define_step_opcode_stub {
    ($name:ident, $($step:pat => $op:expr),* $(,)?) => {
        fn $name(byte: u8) -> Opcode {
            static STEP: AtomicU8 = AtomicU8::new(0);
            let step = STEP.fetch_add(1, Ordering::Relaxed);
            let op = match step {
                $($step => $op,)*
                _ => Opcode::Invalid,
            };
            kani::assert(byte == op as u8, "opcode step stub mismatch");
            kani::assume(byte == op as u8);
            op
        }
    };
}

macro_rules! define_fast_1w_opcode_stub {
    ($name:ident, $op:expr) => {
        const _: () = assert!(Opcode::from_u8(($op) as u8) as u8 == ($op) as u8);
        define_step_opcode_stub!(
            $name,
            0..=1 => Opcode::Ext,
            2 => $op,
            3 => Opcode::LoadSmi,
            4..=5 => Opcode::Return,
            6 => $op,
        );
    };
}

macro_rules! define_slow_2w_opcode_stub {
    ($name:ident, $op:expr) => {
        const _: () = assert!(Opcode::from_u8(($op) as u8) as u8 == ($op) as u8);
        define_step_opcode_stub!(
            $name,
            0..=1 => Opcode::Ext,
            2..=3 => $op,
            4 => Opcode::LoadSmi,
            5..=6 => Opcode::Return,
            7 => $op,
        );
    };
}

macro_rules! define_ext_step_stub {
    ($name:ident, $specific:expr) => {
        const _: () = assert!(matches!(
            ExtOp::from_byte(($specific) as u8),
            Some(op) if op as u16 == ($specific) as u16
        ));
        fn $name(raw: u8) -> Option<ExtOp> {
            static STEP: AtomicU8 = AtomicU8::new(0);
            let step = STEP.fetch_add(1, Ordering::Relaxed);
            let op = if step == 0 { ExtOp::Nop } else { $specific };
            kani::assert(raw == op as u8, "ext step stub mismatch");
            kani::assume(raw == op as u8);
            Some(op)
        }
    };
}

const _: () = assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
const _: () = assert!(Opcode::from_u8(Opcode::LoadSmi as u8) as u8 == Opcode::LoadSmi as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Switch as u8) as u8 == Opcode::Switch as u8);
const _: () = assert!(Opcode::from_u8(Opcode::Jmp as u8) as u8 == Opcode::Jmp as u8);
const _: () = assert!(matches!(
    ExtOp::from_byte(ExtOp::Nop as u8),
    Some(op) if op as u16 == ExtOp::Nop as u16
));

define_fast_1w_opcode_stub!(stub_opcode_jmp, Opcode::Jmp);
define_fast_1w_opcode_stub!(stub_opcode_jmp_if_false, Opcode::JmpIfFalse);
define_fast_1w_opcode_stub!(stub_opcode_jmp_if_true, Opcode::JmpIfTrue);
define_fast_1w_opcode_stub!(stub_opcode_lt_jmp_false, Opcode::LtJmpFalse);
define_fast_1w_opcode_stub!(stub_opcode_le_jmp_false, Opcode::LeJmpFalse);
define_fast_1w_opcode_stub!(stub_opcode_eq_jmp_false, Opcode::EqJmpFalse);

define_slow_2w_opcode_stub!(stub_opcode_lt_jmp_false_imm, Opcode::LtJmpFalseImm);
define_slow_2w_opcode_stub!(stub_opcode_le_jmp_false_imm, Opcode::LeJmpFalseImm);
define_slow_2w_opcode_stub!(stub_opcode_eq_jmp_false_imm, Opcode::EqJmpFalseImm);
define_slow_2w_opcode_stub!(stub_opcode_add_int_imm_jmp, Opcode::AddIntImmJmp);
define_slow_2w_opcode_stub!(stub_opcode_update_numeric_jmp, Opcode::UpdateNumericJmp);
define_slow_2w_opcode_stub!(stub_opcode_cmp_jmp, Opcode::CmpJmp);
define_slow_2w_opcode_stub!(stub_opcode_cmp_imm_jmp, Opcode::CmpImmJmp);
define_slow_2w_opcode_stub!(stub_opcode_cmp_prim_jmp, Opcode::CmpPrimJmp);
define_slow_2w_opcode_stub!(stub_opcode_cmp_const_jmp, Opcode::CmpConstJmp);

define_step_opcode_stub!(
    stub_opcode_step_lt_jmp,
    0..=1 => Opcode::Ext,
    2..=3 => Opcode::LoadSmi,
    4..=5 => Opcode::StepLtJmp,
    6..=7 => Opcode::Return,
    8 => Opcode::StepLtJmp,
);

define_step_opcode_stub!(
    stub_opcode_switch_const,
    0..=1 => Opcode::Switch,
    2..=4 => Opcode::Jmp,
    5..=7 => Opcode::Jmp,
    8..=9 => Opcode::Return,
);

define_step_opcode_stub!(
    stub_opcode_switch_typeof,
    0..=1 => Opcode::Switch,
    2..=9 => Opcode::Jmp,
    10..=17 => Opcode::Jmp,
    18..=19 => Opcode::Return,
);

define_step_opcode_stub!(
    stub_opcode_ext_slow,
    0..=3 => Opcode::Ext,
    4 => Opcode::LoadSmi,
    5..=6 => Opcode::Return,
    7 => Opcode::Ext,
);

define_step_opcode_stub!(
    stub_opcode_yield,
    0..=3 => Opcode::Ext,
    4..=5 => Opcode::Jmp,
    6..=7 => Opcode::Return,
);

fn stub_ext_nop(raw: u8) -> Option<ExtOp> {
    kani::assert(raw == ExtOp::Nop as u8, "ext step stub mismatch");
    kani::assume(raw == ExtOp::Nop as u8);
    Some(ExtOp::Nop)
}

define_ext_step_stub!(stub_ext_jmp_if_nullish, ExtOp::JmpIfNullish);
define_ext_step_stub!(stub_ext_jmp_if_not_nullish, ExtOp::JmpIfNotNullish);
define_ext_step_stub!(stub_ext_find_scope, ExtOp::FindScope);
define_ext_step_stub!(stub_ext_yield, ExtOp::Yield);
define_ext_step_stub!(stub_ext_yield_star, ExtOp::YieldStar);
define_ext_step_stub!(stub_ext_for_in_next, ExtOp::ForInNext);
define_ext_step_stub!(stub_ext_iter_open, ExtOp::IterOpen);
define_ext_step_stub!(stub_ext_iter_skip_close, ExtOp::IterSkipClose);
define_ext_step_stub!(stub_ext_iter_step_pair, ExtOp::IterStepPair);
define_ext_step_stub!(stub_ext_async_iter_open, ExtOp::AsyncIterOpen);
define_ext_step_stub!(stub_ext_async_iter_step, ExtOp::AsyncIterStep);
define_ext_step_stub!(stub_ext_unpack_array, ExtOp::UnpackArray);

#[allow(dead_code)]
fn main() {}
