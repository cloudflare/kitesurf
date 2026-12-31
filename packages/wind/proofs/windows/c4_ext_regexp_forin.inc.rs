// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::compiler::bytecode::REGEXP_SEARCH_LIT;

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_new_regexp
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
fn prove_c4_new_regexp_instructions() {
    let (hdr, payload, max_regs, mut body) = build_ext_body(ExtOp::NewRegExp);
    let consts_len: u8 = kani::any();
    kani::assume(consts_len <= 4);
    body.consts = symbolic_consts(consts_len);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let arg0 = decode_bx(hdr);
    let dst = usize::from(arg0 as u8);
    let mode = (arg0 >> 8) as u8;
    let const_idx = (payload & 0xFFFF) as usize;

    kani::cover!(
        mode == 0 && dst + 1 == limit,
        "NewRegExp mode 0 hits max_regs"
    );
    kani::cover!(
        mode == REGEXP_REPLACE_LIT && dst + 4 == limit,
        "NewRegExp replace mode hits max_regs"
    );
    kani::cover!(
        mode == REGEXP_TEST_LIT && dst + 3 == limit,
        "NewRegExp test mode hits max_regs"
    );
    kani::cover!(
        mode == REGEXP_SEARCH_LIT && dst + 3 == limit,
        "NewRegExp search mode hits max_regs"
    );

    assert!(
        const_idx < usize::from(consts_len),
        "NewRegExp const index out of bounds"
    );
    match mode {
        0 => assert!(dst < limit, "NewRegExp dst register out of bounds"),
        REGEXP_REPLACE_LIT => assert!(
            dst <= 252 && dst + 4 <= limit && dst + 4 <= 256,
            "NewRegExp replace window out of bounds"
        ),
        REGEXP_TEST_LIT => assert!(
            dst <= 253 && dst + 3 <= limit && dst + 3 <= 256,
            "NewRegExp test window out of bounds"
        ),
        REGEXP_SEARCH_LIT => assert!(
            dst <= 253 && dst + 3 <= limit && dst + 3 <= 256,
            "NewRegExp search window out of bounds"
        ),
        _ => panic!("unexpected NewRegExp mode accepted"),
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
    crate::compiler::verify::proof::stub_ext_op_for_in_start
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
fn prove_c4_for_in_start_instructions() {
    let (hdr, payload, max_regs, body) = build_ext_body(ExtOp::ForInStart);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_instructions(&body, &mut jumps, |_| {}).is_ok());

    let limit = usize::from(max_regs);
    let dst = usize::from(decode_bx(hdr) as u8);
    let src = usize::from(payload as u8);

    // ForInStart has no 256-register cap because the VM widens dst to usize before
    // indexing the dst..dst+4 window, so only max_regs bounds it.
    kani::cover!(
        dst + 4 == limit && limit <= 256,
        "ForInStart reaches max_regs in fast frame"
    );
    kani::cover!(
        dst == 255 && limit == 259,
        "ForInStart permits wide frame past 256 registers"
    );

    assert!(src < limit, "ForInStart src register out of bounds");
    assert!(dst + 3 < limit, "ForInStart window exceeds max_regs");
    assert!(dst + 4 <= limit, "ForInStart window exceeds max_regs");
}
