// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn check_call_operands(word: u32, max_regs: u16) {
    let op = CallOperands::decode(word);
    let a = usize::from(op.a());
    let argc = usize::from(op.argc());
    let limit = usize::from(max_regs);
    let end = a + argc + 2;

    kani::cover!(
        end == limit && limit <= 256 && argc > 0,
        "accepted Call reaches max_regs with args"
    );
    kani::cover!(
        end == 256 && limit > 256,
        "accepted Call reaches 256-register window cap"
    );

    assert!(a < limit && a <= 254, "Call dst register out of bounds");
    assert!(
        a + 1 < limit && a + 1 <= 255,
        "Call receiver register out of bounds"
    );
    assert!(end <= limit, "Call window exceeds max_regs");
    assert!(end <= 256, "Call window exceeds 256-register cap");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call
)]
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
fn prove_c1_call_instructions() {
    let (word, max_regs, body) = build_base_body(number::Call);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());
    check_call_operands(word, max_regs);
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call
)]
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
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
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
fn prove_c1_call_chunk() {
    let (word, max_regs, body) = build_base_body(number::Call);
    kani::assume(super::verify_chunk(&body).is_ok());
    check_call_operands(word, max_regs);
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call_method_ic
)]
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
fn prove_c1_call_method_ic_instructions() {
    let (word, max_regs, mut body) = build_base_body(number::CallMethodIc);
    let ic_len: u8 = kani::any();
    kani::assume(ic_len <= 2);
    body.ic_atoms = symbolic_ic_atoms(ic_len);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let op = CallOperands::decode(word);
    let a = usize::from(op.a());
    let argc = usize::from(op.argc());
    let limit = usize::from(max_regs);
    let end = a + argc + 2;

    kani::cover!(
        end == limit && usize::from(op.c()) + 1 == usize::from(ic_len),
        "accepted CallMethodIc hits window and IC upper bounds"
    );

    assert!(
        a < limit && a <= 254,
        "CallMethodIc dst register out of bounds"
    );
    assert!(
        a + 1 < limit && a + 1 <= 255,
        "CallMethodIc receiver register out of bounds"
    );
    assert!(end <= limit, "CallMethodIc window exceeds max_regs");
    assert!(end <= 256, "CallMethodIc window exceeds 256-register cap");
    assert!(
        usize::from(op.c()) < usize::from(ic_len),
        "CallMethodIc inline cache index out of bounds"
    );
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_construct
)]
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
fn prove_c1_construct_instructions() {
    let (word, max_regs, body) = build_base_body(number::Construct);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let op = ConstructOperands::decode(word);
    let limit = usize::from(max_regs);
    let end = usize::from(op.a()) + usize::from(op.argc()) + 1;

    kani::cover!(
        end == limit && op.argc() > 0,
        "accepted Construct fills window to max_regs"
    );

    assert!(
        usize::from(op.a()) < limit,
        "Construct dst register out of bounds"
    );
    assert!(end <= limit, "Construct window exceeds max_regs");
    assert!(end <= 256, "Construct window exceeds 256-register cap");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_apply_arguments
)]
#[kani::stub(super::verify_ext, crate::compiler::verify::proof::stub_verify_ext)]
#[kani::stub(
    super::const_arrays::is_strict_key,
    crate::compiler::verify::proof::stub_is_strict_key
)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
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
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_c1_apply_arguments_instructions() {
    let (word, max_regs, body) = build_base_body(number::ApplyArguments);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let op = Reg2::decode(word);
    let a = usize::from(op.a());
    let list = usize::from(op.b());
    let limit = usize::from(max_regs);
    let end = a + 4;

    kani::cover!(
        end == limit && list + 1 == limit,
        "accepted ApplyArguments hits window and list bounds"
    );

    assert!(a <= 252, "ApplyArguments dst register out of bounds");
    assert!(end <= limit, "ApplyArguments window exceeds max_regs");
    assert!(end <= 256, "ApplyArguments window exceeds 256-register cap");
    assert!(list < limit, "ApplyArguments list register out of bounds");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_load_prims
)]
#[kani::stub(super::verify_ext, crate::compiler::verify::proof::stub_verify_ext)]
#[kani::stub(
    super::const_arrays::is_strict_key,
    crate::compiler::verify::proof::stub_is_strict_key
)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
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
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_c1_load_prims_instructions() {
    let (word, max_regs, body) = build_base_body(number::LoadPrims);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let op = LoadPrimsOperands::decode(word);
    let start = usize::from(op.base());
    let count = usize::from(op.count());
    let limit = usize::from(max_regs);
    let end = start + count;
    let prim = op.prim();

    kani::cover!(
        end == limit && count > 0 && prim == PrimKind::Empty as u8,
        "accepted LoadPrims fills Empty up to max_regs"
    );
    kani::cover!(
        count == 0 && start == limit && limit <= 256,
        "accepted zero-count LoadPrims allows base == max_regs"
    );

    assert!(end <= limit, "LoadPrims window exceeds max_regs");
    assert!(end <= 256, "LoadPrims window exceeds 256-register cap");
    assert!(
        prim == PrimKind::Undefined as u8 || prim == PrimKind::Empty as u8,
        "LoadPrims prim immediate out of range"
    );
}
