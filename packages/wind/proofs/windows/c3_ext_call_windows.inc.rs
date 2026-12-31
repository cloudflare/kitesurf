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
    crate::compiler::verify::proof::stub_ext_op_call_spread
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
fn prove_c3_call_spread_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::CallSpread);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let arg0 = decode_bx(hdr);
    let dst = arg0 as u8;
    let b0 = payload as u8;
    let b1 = (payload >> 8) as u8;
    let b2 = (payload >> 16) as u8;
    let b3 = (payload >> 24) as u8;
    let obj_reg = (arg0 >> 8) as u8;
    let extra = usize::from(b2 == SPREAD_TAIL_MODE);
    let end = usize::from(b0) + (usize::from(b1) + extra).max(1);

    kani::cover!(
        b2 == SPREAD_REST_MODE && usize::from(obj_reg) + 1 == limit,
        "CallSpread SPREAD_REST_MODE hits obj_reg bound"
    );
    kani::cover!(
        b2 == SPREAD_TAIL_MODE && end == limit,
        "CallSpread SPREAD_TAIL_MODE hits tail bound without u8 wrap"
    );
    kani::cover!(
        b2 == 0 && b1 > 0 && end == limit,
        "CallSpread plain window hits max_regs"
    );

    assert!(
        usize::from(dst) < limit && usize::from(dst) <= 254,
        "CallSpread dst register out of bounds"
    );
    assert!(
        usize::from(dst) + 1 < limit && usize::from(dst) + 1 <= 255,
        "CallSpread receiver register out of bounds"
    );
    assert!(
        usize::from(b0) < limit,
        "CallSpread base register out of bounds"
    );
    assert!(
        usize::from(b3) < limit,
        "CallSpread leading register out of bounds"
    );
    if b2 == SPREAD_REST_MODE {
        assert!(
            usize::from(obj_reg) < limit,
            "CallSpread obj_reg out of bounds"
        );
    }
    if b2 == SPREAD_TAIL_MODE {
        assert!(
            usize::from(b0) + usize::from(b1) <= usize::from(u8::MAX),
            "CallSpread tail prefix wraps u8"
        );
    }
    assert!(end <= limit, "CallSpread window exceeds max_regs");
    assert!(end <= 256, "CallSpread window exceeds 256-register cap");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_construct_spread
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
fn prove_c3_construct_spread_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::ConstructSpread);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let arg0 = decode_bx(hdr);
    let dst = arg0 as u8;
    let b0 = payload as u8;
    let b1 = (payload >> 8) as u8;
    let b2 = (payload >> 16) as u8;
    let b3 = (payload >> 24) as u8;
    let obj_reg = (arg0 >> 8) as u8;
    let extra = usize::from(b2 == SPREAD_TAIL_MODE);
    let end = usize::from(b0) + (usize::from(b1) + extra).max(1);

    kani::cover!(
        b2 == SPREAD_REST_MODE && usize::from(obj_reg) + 1 == limit,
        "ConstructSpread SPREAD_REST_MODE hits obj_reg bound"
    );
    kani::cover!(
        b2 == SPREAD_TAIL_MODE && end == limit,
        "ConstructSpread SPREAD_TAIL_MODE hits tail bound"
    );

    assert!(
        usize::from(dst) < limit,
        "ConstructSpread dst register out of bounds"
    );
    assert!(
        usize::from(b0) < limit,
        "ConstructSpread base register out of bounds"
    );
    assert!(
        usize::from(b3) < limit,
        "ConstructSpread leading register out of bounds"
    );
    if b2 == SPREAD_REST_MODE {
        assert!(
            usize::from(obj_reg) < limit,
            "ConstructSpread obj_reg out of bounds"
        );
    }
    if b2 == SPREAD_TAIL_MODE {
        assert!(
            usize::from(b0) + usize::from(b1) <= usize::from(u8::MAX),
            "ConstructSpread tail prefix wraps u8"
        );
    }
    assert!(end <= limit, "ConstructSpread window exceeds max_regs");
    assert!(
        end <= 256,
        "ConstructSpread window exceeds 256-register cap"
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
    crate::compiler::verify::proof::stub_ext_op_super_construct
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
fn prove_c3_super_construct_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::SuperConstruct);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let arg0 = decode_bx(hdr);
    let dst = arg0 as u8;
    let b0 = payload as u8;
    let b1 = (payload >> 8) as u8;
    let b2 = (payload >> 16) as u8;
    let b3 = (payload >> 24) as u8;
    let end = usize::from(b0) + usize::from(b1).max(1);

    kani::cover!(
        b1 > 0 && end == limit && usize::from(b3) + 1 == limit,
        "SuperConstruct hits window and new_target bounds"
    );
    kani::cover!(
        b2 == 1 && b1 == 0 && usize::from(b0) + 1 == limit && limit <= 256,
        "SuperConstruct with b1 == 0 hits max_regs at b0"
    );

    assert!(
        usize::from(dst) < limit,
        "SuperConstruct dst register out of bounds"
    );
    assert!(
        usize::from(b0) < limit,
        "SuperConstruct base register out of bounds"
    );
    assert!(
        usize::from(b3) < limit,
        "SuperConstruct new_target register out of bounds"
    );
    assert!(end <= limit, "SuperConstruct window exceeds max_regs");
    assert!(end <= 256, "SuperConstruct window exceeds 256-register cap");
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_dynamic_import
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
fn prove_c3_dynamic_import_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::DynamicImport);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let arg0 = decode_bx(hdr);
    let dst = arg0 as u8;
    let b0 = payload as u8;
    let b1 = (payload >> 8) as u8;
    let b3 = (payload >> 24) as u8;
    let end = usize::from(b0) + usize::from(b1).max(1);

    kani::cover!(
        b1 > 1 && end == limit,
        "DynamicImport covers spec and opts within max_regs"
    );
    kani::cover!(
        b1 == 0 && usize::from(b0) + 1 == limit && limit <= 256,
        "DynamicImport with b1 == 0 hits max_regs at b0"
    );

    assert!(
        usize::from(dst) < limit,
        "DynamicImport dst register out of bounds"
    );
    assert!(
        usize::from(b0) < limit,
        "DynamicImport spec register out of bounds"
    );
    assert!(
        usize::from(b3) < limit,
        "DynamicImport options register out of bounds"
    );
    assert!(end <= limit, "DynamicImport window exceeds max_regs");
    assert!(end <= 256, "DynamicImport window exceeds 256-register cap");
    if b1 > 1 {
        assert!(
            usize::from(b0) + 1 < limit && usize::from(b0) + 1 <= 255,
            "DynamicImport spec and opts registers out of bounds"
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
    crate::compiler::verify::proof::stub_ext_op_call_direct_eval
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
fn prove_c3_call_direct_eval_instructions() {
    let (hdr, payload, max_regs, mut body) = build_ext_body(ExtOp::CallDirectEval);
    let consts_len: u8 = kani::any();
    kani::assume(consts_len <= 4);
    body.consts = symbolic_consts(consts_len);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let arg0 = decode_bx(hdr);
    let dst = arg0 as u8;
    let b0 = payload as u8;
    let b1 = (payload >> 8) as u8;
    let a = usize::from(dst);
    let source = (arg0 >> 8) as u8;
    let argc = usize::from(b0);
    let end = a + argc + 2;
    let const_idx = (payload >> 16) as usize;

    // verify.rs accepts a == 254 and b0 == 0 (end == 256); vm/direct_eval.rs:836 adds
    // args.reg0() + 2 in u8 when b1 & 2 != 0, so the spread path can wrap there.
    kani::cover!(
        source != SCOPE_FROM_CLOSURE && end == limit && argc > 0,
        "CallDirectEval covers explicit scope and args"
    );
    kani::cover!(
        source == SCOPE_FROM_CLOSURE && a == 254 && argc == 0 && (b1 & 2 != 0),
        "CallDirectEval witnesses accepted a == 254 spread edge case"
    );

    assert!(
        a < limit && a <= 254,
        "CallDirectEval dst register out of bounds"
    );
    assert!(
        a + 1 < limit && a + 1 <= 255,
        "CallDirectEval receiver register out of bounds"
    );
    assert!(end <= limit, "CallDirectEval window exceeds max_regs");
    assert!(end <= 256, "CallDirectEval window exceeds 256-register cap");
    if source != SCOPE_FROM_CLOSURE {
        assert!(
            usize::from(source) < limit,
            "CallDirectEval source register out of bounds"
        );
    }
    assert!(
        const_idx < usize::from(consts_len),
        "CallDirectEval const index out of bounds"
    );
}
