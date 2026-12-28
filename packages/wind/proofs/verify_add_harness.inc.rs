// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn build_add_body() -> (u32, u16, crate::compiler::bytecode::ChunkBody) {
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let word = u32::from_le_bytes([crate::compiler::bytecode::number::Add, a, b, c]);
    let max_regs: u16 = kani::any();
    let ret = crate::compiler::bytecode::encode_abx(
        crate::compiler::bytecode::Opcode::Return,
        0,
        crate::compiler::bytecode::RETURN_UNDEFINED,
    );
    let body = crate::compiler::bytecode::ChunkBody {
        max_regs,
        code: Box::new([word, ret]),
        ..crate::compiler::bytecode::ChunkBody::default()
    };
    (word, max_regs, body)
}

fn check_add_operands(word: u32, max_regs: u16) {
    // Repeat the Add arm's three decoded operands here; vm/dispatch.rs is not compiled in.
    // Cover ensures the assumptions are non-vacuous up to the highest valid register slot.
    let dst = usize::from(crate::compiler::bytecode::decode_a(word));
    let left = usize::from(crate::compiler::bytecode::decode_b(word));
    let right = usize::from(crate::compiler::bytecode::decode_c(word));
    let limit = usize::from(max_regs);

    kani::cover!(
        dst + 1 == limit,
        "an accepted Add uses the highest register"
    );

    assert!(dst < limit, "Add dst register out of bounds");
    assert!(left < limit, "Add left register out of bounds");
    assert!(right < limit, "Add right register out of bounds");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    super::verify_instruction_slow,
    crate::compiler::verify::proof::stub_verify_instruction_slow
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
fn prove_add_verify_instructions() {
    let (word, max_regs, body) = build_add_body();
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());
    check_add_operands(word, max_regs);
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    super::verify_instruction_slow,
    crate::compiler::verify::proof::stub_verify_instruction_slow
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
fn prove_add_verify_chunk() {
    let (word, max_regs, body) = build_add_body();
    kani::assume(super::verify_chunk(&body).is_ok());
    check_add_operands(word, max_regs);
}

// Fail the proof if Add or Return ever enters cold-opcode or table-only verifier paths.
// Because unreachable paths assert false, pruning them cannot hide an accepted bad word.
fn stub_verify_instruction_slow(
    _body: &crate::compiler::bytecode::ChunkBody,
    _pc: usize,
    _word: u32,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<usize, super::JsError> {
    kani::assert(false, "verify_instruction_slow reached for Add");
    Err(crate::parser::PError::stub())
}

fn stub_verify_const_arrays(
    _body: &crate::compiler::bytecode::ChunkBody,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_const_arrays reached for Add");
    Err(crate::parser::PError::stub())
}

fn stub_verify_class_defs(
    _body: &crate::compiler::bytecode::ChunkBody,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_class_defs reached for Add");
    Err(crate::parser::PError::stub())
}

fn stub_verify_chunk_large(
    _body: &crate::compiler::bytecode::ChunkBody,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_chunk_large reached for Add");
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

#[allow(dead_code)]
fn main() {}
