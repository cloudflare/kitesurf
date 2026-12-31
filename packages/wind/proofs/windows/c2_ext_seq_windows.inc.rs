// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_new_array
)]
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
fn prove_c2_new_array_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::NewArray);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let dst = usize::from(decode_bx(hdr) as u8);
    let start = usize::from(payload as u8);
    let raw_count = payload >> 8;
    let end = start + usize::from(raw_count as u8);

    kani::cover!(
        end == limit && raw_count >= 3,
        "accepted NewArray reaches max_regs with >= 3 elements"
    );

    assert!(dst < limit, "NewArray dst register out of bounds");
    assert!(raw_count <= u32::from(u8::MAX), "NewArray count exceeds u8");
    assert!(end <= limit, "NewArray window exceeds max_regs");
    assert!(end <= 256, "NewArray window exceeds 256-register cap");
    if raw_count >= 3 {
        assert!(
            start + 2 < limit && start + 2 <= 255,
            "NewArray element registers out of bounds"
        );
    }
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_new_array_with_spread
)]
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
fn prove_c2_new_array_with_spread_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::NewArrayWithSpread);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let dst = usize::from(decode_bx(hdr) as u8);
    let start = usize::from(payload as u8);
    let raw_count = payload >> 8;
    let end = start + usize::from(raw_count as u8);

    kani::cover!(
        end == limit && raw_count > 0,
        "accepted NewArrayWithSpread reaches max_regs"
    );

    assert!(dst < limit, "NewArrayWithSpread dst register out of bounds");
    assert!(
        raw_count <= u32::from(u8::MAX),
        "NewArrayWithSpread count exceeds u8"
    );
    assert!(end <= limit, "NewArrayWithSpread window exceeds max_regs");
    assert!(
        end <= 256,
        "NewArrayWithSpread window exceeds 256-register cap"
    );
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_template_concat
)]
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
fn prove_c2_template_concat_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::TemplateConcat);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let dst = usize::from(decode_bx(hdr) as u8);
    let start = usize::from(payload as u8);
    let count = usize::from((payload >> 8) as u8);
    let end = start + count;

    kani::cover!(
        end == limit && count > 0,
        "accepted TemplateConcat fills window to max_regs"
    );

    assert!(dst < limit, "TemplateConcat dst register out of bounds");
    assert!(end <= limit, "TemplateConcat window exceeds max_regs");
    assert!(end <= 256, "TemplateConcat window exceeds 256-register cap");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_add_join
)]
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
fn prove_c2_add_join_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::AddJoin);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let dst = usize::from(decode_bx(hdr) as u8);
    let start = usize::from(payload as u8);
    let count = usize::from((payload >> 8) as u8);
    let end = start + count;

    kani::cover!(
        end == limit && count > 0,
        "accepted AddJoin fills window to max_regs"
    );

    assert!(dst < limit, "AddJoin dst register out of bounds");
    assert!(end <= limit, "AddJoin window exceeds max_regs");
    assert!(end <= 256, "AddJoin window exceeds 256-register cap");
}
