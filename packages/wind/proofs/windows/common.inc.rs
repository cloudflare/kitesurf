// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;
use std::string::String;

use crate::compiler::bytecode::{
    CallOperands, ChunkBody, ConstructOperands, ExtOp, LoadPrimsOperands, Opcode, PrimKind, Reg2,
    REGEXP_REPLACE_LIT, REGEXP_TEST_LIT, RETURN_UNDEFINED, SCOPE_FROM_CLOSURE, SPREAD_REST_MODE,
    SPREAD_TAIL_MODE, decode_bx, encode_abx, number,
};

fn ret_undefined() -> u32 {
    encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)
}

fn build_base_body(op_byte: u8) -> (u32, u16, ChunkBody) {
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let max_regs: u16 = kani::any();
    let word = u32::from_le_bytes([op_byte, a, b, c]);
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, ret_undefined()]),
        ..ChunkBody::default()
    };
    (word, max_regs, body)
}

fn build_ext_body(ext_op: ExtOp) -> (u32, u32, u16, ChunkBody) {
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let hdr = encode_abx(Opcode::Ext, ext_op as u8, arg0);
    let body = ChunkBody {
        max_regs,
        code: Box::new([hdr, payload, ret_undefined()]),
        ..ChunkBody::default()
    };
    (hdr, payload, max_regs, body)
}

fn symbolic_consts(len: u8) -> Vec<crate::value::Value> {
    let v = crate::value::Value::UNDEFINED;
    let mut consts = vec![v, v, v, v];
    consts.truncate(usize::from(len));
    consts
}

fn symbolic_ic_atoms(len: u8) -> Box<[crate::atom::Atom]> {
    let a = crate::atom::Atom(0);
    match len {
        0 => Box::new([]),
        1 => Box::new([a]),
        _ => Box::new([a, a]),
    }
}

fn stub_verify_instruction_slow(
    _body: &ChunkBody,
    _pc: usize,
    _word: u32,
    _jumps: &mut SmallVec<[(usize, i64); 8]>,
    _scan_bits: &mut u8,
    _last_iter_step: &mut usize,
) -> Result<usize, super::JsError> {
    kani::assert(false, "verify_instruction_slow reached unexpectedly");
    Err(crate::parser::PError::stub())
}

fn stub_verify_ext(
    _body: &ChunkBody,
    _word: u32,
    _payload: u32,
    _pc: usize,
    _jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_ext reached unexpectedly");
    Err(crate::parser::PError::stub())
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

// Every caller of these error builders immediately returns Err without reading the message.
// Returning a static error removes symbolic string-formatting loops without changing verdicts.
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

fn stub_is_strict_key(_constant: crate::value::Value) -> bool {
    kani::assert(false, "is_strict_key reached unexpectedly");
    false
}

// Error messages built in verify.rs are discarded by stub_invalid without being read.
// Returning an empty String avoids RawVec allocations on error paths without changing verdicts.
fn stub_string_with_capacity(_capacity: usize) -> String {
    String::new()
}

fn stub_string_push_str(_s: &mut String, _string: &str) {}

fn stub_string_push(_s: &mut String, _ch: char) {}

static mut DECODE_STEP: u8 = 0;

// Single-threaded Kani harnesses call decode_op in a fixed order across the two words.
// Returning concrete discriminants lets CBMC prune dead arms while asserting byte equality.
fn next_decode_step() -> u8 {
    unsafe {
        let step = DECODE_STEP;
        DECODE_STEP = step.wrapping_add(1);
        step
    }
}

macro_rules! define_fast_op_stub {
    ($fn_name:ident, $op:expr) => {
        fn $fn_name(byte: u8) -> Opcode {
            const _: () = assert!(Opcode::from_u8($op as u8) as u8 == $op as u8);
            const _: () =
                assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
            let step = next_decode_step();
            if step == 0 {
                kani::assert(byte == $op as u8, "step 0 opcode byte mismatch");
                $op
            } else {
                kani::assert(
                    byte == Opcode::Return as u8,
                    "trailing opcode byte mismatch",
                );
                Opcode::Return
            }
        }
    };
}

macro_rules! define_slow_op_stub {
    ($fn_name:ident, $op:expr) => {
        fn $fn_name(byte: u8) -> Opcode {
            const _: () = assert!(Opcode::from_u8($op as u8) as u8 == $op as u8);
            const _: () =
                assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
            let step = next_decode_step();
            if step < 2 {
                kani::assert(byte == $op as u8, "slow opcode byte mismatch");
                $op
            } else {
                kani::assert(
                    byte == Opcode::Return as u8,
                    "trailing opcode byte mismatch",
                );
                Opcode::Return
            }
        }
    };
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

define_fast_op_stub!(stub_from_u8_call, Opcode::Call);
define_fast_op_stub!(stub_from_u8_call_method_ic, Opcode::CallMethodIc);
define_fast_op_stub!(stub_from_u8_construct, Opcode::Construct);
define_slow_op_stub!(stub_from_u8_apply_arguments, Opcode::ApplyArguments);
define_slow_op_stub!(stub_from_u8_load_prims, Opcode::LoadPrims);
define_slow_op_stub!(stub_from_u8_ext, Opcode::Ext);

define_ext_op_stub!(stub_ext_op_new_array, ExtOp::NewArray);
define_ext_op_stub!(stub_ext_op_new_array_with_spread, ExtOp::NewArrayWithSpread);
define_ext_op_stub!(stub_ext_op_template_concat, ExtOp::TemplateConcat);
define_ext_op_stub!(stub_ext_op_add_join, ExtOp::AddJoin);
define_ext_op_stub!(stub_ext_op_call_spread, ExtOp::CallSpread);
define_ext_op_stub!(stub_ext_op_construct_spread, ExtOp::ConstructSpread);
define_ext_op_stub!(stub_ext_op_super_construct, ExtOp::SuperConstruct);
define_ext_op_stub!(stub_ext_op_dynamic_import, ExtOp::DynamicImport);
define_ext_op_stub!(stub_ext_op_call_direct_eval, ExtOp::CallDirectEval);
define_ext_op_stub!(stub_ext_op_new_regexp, ExtOp::NewRegExp);
define_ext_op_stub!(stub_ext_op_for_in_start, ExtOp::ForInStart);
