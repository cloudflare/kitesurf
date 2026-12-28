// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkBody, ChunkCold, Opcode, RETURN_UNDEFINED};
use crate::compiler::bytecode::{Reg1Bx, Reg3, number};

#[inline(always)]
fn make_ret() -> u32 {
    crate::compiler::bytecode::encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)
}

#[inline(always)]
fn make_cold_atoms(len: usize) -> Option<Box<ChunkCold>> {
    let mut atoms = Vec::from([Atom(0); 4]);
    atoms.truncate(len);
    Some(Box::new(ChunkCold {
        atoms,
        ..ChunkCold::default()
    }))
}

fn check_reg3_bounds(word: u32, max_regs: u16) -> (usize, usize) {
    let op = Reg3::decode(word);
    let limit = usize::from(max_regs);
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    assert!(a < limit, "Reg3 a register out of bounds");
    assert!(b < limit, "Reg3 b register out of bounds");
    assert!(c < limit, "Reg3 c register out of bounds");
    (a, limit)
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    <smallvec::SmallVec<[(usize, i64); 8]>>::push,
    crate::compiler::verify::proof::stub_smallvec_push
)]
#[kani::stub(
    super::verify_instruction_slow,
    crate::compiler::verify::proof::stub_slow_reject_checked
)]
#[kani::stub(super::check_window, crate::compiler::verify::proof::stub_check_window)]
#[kani::stub(
    crate::compiler::bytecode::SpanTable::verify_indexed,
    crate::compiler::verify::proof::stub_verify_indexed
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
    super::verify_chunk_large,
    crate::compiler::verify::proof::stub_verify_chunk_large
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
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_slow_dispatch_chunk() {
    let idx: usize = kani::any();
    kani::assume(idx < 4);
    let op_byte = match idx {
        0 => number::GetElemAt,
        1 => number::SetElemAt,
        2 => number::AddWrap,
        _ => number::SetGlobalSlot,
    };
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    kani::assume(max_regs >= 1);
    let word = u32::from_le_bytes([op_byte, a, b, c]);
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, payload, make_ret()]),
        ..ChunkBody::default()
    };
    assert!(
        super::verify_chunk(&body).is_err(),
        "verify_chunk bypassed verify_instruction_slow"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(
    <smallvec::SmallVec<[(usize, i64); 8]>>::push,
    crate::compiler::verify::proof::stub_smallvec_push
)]
#[kani::stub(super::check_window, crate::compiler::verify::proof::stub_check_window)]
#[kani::stub(super::verify_ext, crate::compiler::verify::proof::stub_verify_ext)]
#[kani::stub(
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
)]
#[kani::stub(
    super::const_arrays::is_strict_key,
    crate::compiler::verify::proof::stub_is_strict_key
)]
#[kani::stub(
    crate::compiler::bytecode::CompareTest::from_payload,
    crate::compiler::verify::proof::stub_compare_test_from_payload
)]
#[kani::stub(
    crate::compiler::bytecode::decode::sign_extend_24,
    crate::compiler::verify::proof::stub_sign_extend_24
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
fn prove_reg3_indexed_slow() {
    let idx: usize = kani::any();
    kani::assume(idx < 3);
    let op_byte = match idx {
        0 => number::GetElemAt,
        1 => number::SetElemAt,
        _ => number::AddWrap,
    };
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    kani::assume(max_regs >= 1);
    let truncated: bool = kani::any();
    let word = u32::from_le_bytes([op_byte, a, b, c]);
    let code: Box<[u32]> = if truncated {
        Box::new([word])
    } else {
        Box::new([word, payload, make_ret()])
    };
    let body = ChunkBody {
        max_regs,
        code,
        ..ChunkBody::default()
    };
    let mut jumps = smallvec::SmallVec::new();
    let mut scan_bits = 0u8;
    let mut last_iter_step = usize::MAX;
    let result = super::verify_instruction_slow(
        &body,
        0,
        word,
        &mut jumps,
        &mut scan_bits,
        &mut last_iter_step,
    );
    kani::assume(result.is_ok());
    let pc = result.ok().unwrap();
    assert!(pc == 2, "slow path pc advance mismatch");
    assert!(
        !truncated && 1 < body.code.len(),
        "truncated instruction accepted"
    );
    let (dst, limit) = check_reg3_bounds(word, max_regs);
    kani::cover!(
        op_byte == number::GetElemAt && dst + 1 == limit,
        "GetElemAt uses the highest register"
    );
    kani::cover!(
        op_byte == number::SetElemAt && dst + 1 == limit,
        "SetElemAt uses the highest register"
    );
    kani::cover!(
        op_byte == number::AddWrap && dst + 1 == limit,
        "AddWrap uses the highest register"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(
    <smallvec::SmallVec<[(usize, i64); 8]>>::push,
    crate::compiler::verify::proof::stub_smallvec_push
)]
#[kani::stub(super::check_window, crate::compiler::verify::proof::stub_check_window)]
#[kani::stub(super::verify_ext, crate::compiler::verify::proof::stub_verify_ext)]
#[kani::stub(
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
)]
#[kani::stub(
    super::const_arrays::is_strict_key,
    crate::compiler::verify::proof::stub_is_strict_key
)]
#[kani::stub(
    crate::compiler::bytecode::CompareTest::from_payload,
    crate::compiler::verify::proof::stub_compare_test_from_payload
)]
#[kani::stub(
    crate::compiler::bytecode::decode::sign_extend_24,
    crate::compiler::verify::proof::stub_sign_extend_24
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
fn prove_set_global_slot_slow() {
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    kani::assume(max_regs >= 1);
    let atoms_len: usize = kani::any();
    kani::assume(atoms_len <= 4);
    let truncated: bool = kani::any();
    let word = u32::from_le_bytes([number::SetGlobalSlot, a, b, c]);
    let code: Box<[u32]> = if truncated {
        Box::new([word])
    } else {
        Box::new([word, payload, make_ret()])
    };
    let mut body = ChunkBody {
        max_regs,
        code,
        ..ChunkBody::default()
    };
    body.cold = make_cold_atoms(atoms_len);
    let mut jumps = smallvec::SmallVec::new();
    let mut scan_bits = 0u8;
    let mut last_iter_step = usize::MAX;
    let result = super::verify_instruction_slow(
        &body,
        0,
        word,
        &mut jumps,
        &mut scan_bits,
        &mut last_iter_step,
    );
    kani::assume(result.is_ok());
    let pc = result.ok().unwrap();
    assert!(pc == 2, "slow path pc advance mismatch");
    assert!(
        !truncated && 1 < body.code.len(),
        "truncated instruction accepted"
    );
    let op = Reg1Bx::decode(word);
    let limit = usize::from(max_regs);
    assert!(
        usize::from(op.a()) < limit,
        "SetGlobalSlot a register out of bounds"
    );
    let name = usize::from(payload as u16);
    assert!(name < atoms_len, "SetGlobalSlot atom index out of bounds");
    kani::cover!(
        usize::from(op.a()) + 1 == limit && name + 1 == atoms_len && atoms_len == 4,
        "SetGlobalSlot uses the highest register and last atom"
    );
    core::mem::forget(body);
}

fn stub_smallvec_push<A: smallvec::Array>(_jumps: &mut smallvec::SmallVec<A>, _value: A::Item) {
    kani::assert(false, "SmallVec::push reached for a non-jump opcode");
}

fn stub_check_window(_base: u8, _count: u16, _max_regs: u16) -> Result<(), super::JsError> {
    kani::assert(false, "check_window reached for a non-window opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_indexed(
    spans: &crate::compiler::bytecode::SpanTable,
    index: &[crate::compiler::bytecode::Checkpoint],
) -> Result<(), &'static str> {
    kani::assert(
        spans.is_empty() && index.is_empty(),
        "verify_indexed stub only handles empty spans",
    );
    Ok(())
}

fn stub_slow_reject_checked(
    body: &ChunkBody,
    pc: usize,
    word: u32,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
    _scan_bits: &mut u8,
    _last_iter_step: &mut usize,
) -> Result<usize, super::JsError> {
    assert!(pc == 0, "slow path reached at unexpected pc");
    assert!(word == body.code[0], "slow path saw wrong instruction word");
    assert!(body.max_regs >= 1, "slow path reached with zero max_regs");
    let op_byte = word as u8;
    kani::cover!(
        op_byte == number::GetElemAt,
        "verify_chunk dispatches GetElemAt to verify_instruction_slow"
    );
    kani::cover!(
        op_byte == number::SetElemAt,
        "verify_chunk dispatches SetElemAt to verify_instruction_slow"
    );
    kani::cover!(
        op_byte == number::AddWrap,
        "verify_chunk dispatches AddWrap to verify_instruction_slow"
    );
    kani::cover!(
        op_byte == number::SetGlobalSlot,
        "verify_chunk dispatches SetGlobalSlot to verify_instruction_slow"
    );
    Err(crate::parser::PError::stub())
}

fn stub_verify_ext(
    _body: &ChunkBody,
    _word: u32,
    _payload: u32,
    _pc: usize,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_ext reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_switch(
    _body: &ChunkBody,
    _pc: usize,
    _slots: usize,
    _jumps_list: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_switch reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_is_strict_key(_constant: crate::value::Value) -> bool {
    kani::assert(false, "is_strict_key reached for a simple hot opcode");
    false
}

fn stub_compare_test_from_payload(_payload: u32) -> Option<crate::compiler::bytecode::CompareTest> {
    kani::assert(
        false,
        "CompareTest::from_payload reached for a simple opcode",
    );
    None
}

fn stub_sign_extend_24(_value: u32) -> i64 {
    kani::assert(false, "sign_extend_24 reached for a non-jump opcode");
    0
}

fn stub_verify_const_arrays(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_const_arrays reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_class_defs(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_class_defs reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_chunk_large(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_chunk_large reached for a simple hot opcode");
    Err(crate::parser::PError::stub())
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

#[allow(dead_code)]
fn main() {}
