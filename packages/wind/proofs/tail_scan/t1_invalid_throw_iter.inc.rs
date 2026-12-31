// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_invalid_or_ret
)]
#[kani::stub(
    super::verify_ext,
    crate::compiler::verify::proof::stub_verify_ext_unreachable
)]
#[kani::stub(
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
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
fn prove_opcode_invalid_rejected() {
    let op_byte: u8 = kani::any();
    kani::assume(op_byte == Opcode::Invalid as u8 || usize::from(op_byte) >= Opcode::COUNT);
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let max_regs: u16 = kani::any();
    let len_choice: u8 = kani::any();
    kani::assume(len_choice <= 2);
    let word = u32::from_le_bytes([op_byte, a, b, c]);
    let res = match len_choice {
        0 => {
            INVALID_MODE.store(0, Ordering::Relaxed);
            INVALID_STEP.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs,
                code: Box::new([word]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            core::mem::forget(body);
            res
        }
        1 => {
            INVALID_MODE.store(1, Ordering::Relaxed);
            INVALID_STEP.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs,
                code: Box::new([word, with_op!(ret_undef(), Opcode::Return)]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            core::mem::forget(body);
            res
        }
        _ => {
            INVALID_MODE.store(2, Ordering::Relaxed);
            INVALID_STEP.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs,
                code: Box::new([
                    with_op!(ret_undef(), Opcode::Return),
                    word,
                    with_op!(ret_undef(), Opcode::Return),
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            core::mem::forget(body);
            res
        }
    };
    assert!(
        res.is_err(),
        "Opcode::Invalid must be rejected unconditionally"
    );
    kani::cover!(
        op_byte == Opcode::Invalid as u8 && max_regs >= 1 && len_choice == 1,
        "explicit Invalid opcode rejected with a trailing return"
    );
    kani::cover!(
        usize::from(op_byte) >= Opcode::COUNT && max_regs >= 1 && len_choice == 2,
        "out-of-range opcode byte rejected after a leading return"
    );
    kani::cover!(
        len_choice == 0 && max_regs >= 1,
        "single-word Invalid chunk rejected"
    );
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext_or_ret
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_throw
)]
#[kani::stub(
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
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
fn prove_ext_throw_instructions() {
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let trailing_ret: bool = kani::any();
    let hdr = with_op!(
        encode_abx(Opcode::Ext, ExtOp::Throw as u8, arg0),
        Opcode::Ext
    );
    EXT_OR_RET_MODE.store(0, Ordering::Relaxed);
    EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
    let truncated = ChunkBody {
        max_regs,
        code: Box::new([hdr]),
        ..ChunkBody::default()
    };
    let mut jumps = SmallVec::new();
    let truncated_res = super::verify_instructions(&truncated, &mut jumps, no_mark);
    core::mem::forget(truncated);
    assert!(
        truncated_res.is_err(),
        "truncated ExtOp::Throw must fail verification"
    );
    let code: Box<[u32]> = if trailing_ret {
        Box::new([hdr, payload, with_op!(ret_undef(), Opcode::Return)])
    } else {
        Box::new([hdr, payload])
    };
    let body = ChunkBody {
        max_regs,
        code,
        ..ChunkBody::default()
    };
    let mut jumps = SmallVec::new();
    let res = if trailing_ret {
        EXT_OR_RET_MODE.store(0, Ordering::Relaxed);
        EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
        let res = super::verify_instructions(&body, &mut jumps, no_mark);
        res
    } else {
        EXT_OR_RET_MODE.store(1, Ordering::Relaxed);
        EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
        let res = super::verify_instructions(&body, &mut jumps, no_mark);
        res
    };
    kani::assume(res.is_ok());
    assert!(
        usize::from(arg0 as u8) < usize::from(max_regs),
        "Throw register out of bounds"
    );
    assert!(jumps.is_empty(), "Throw must record no jumps");
    assert!(
        crate::compiler::bytecode::entry::scan_ext(ExtOp::Throw as u8) == 0,
        "Throw must contribute no scan bits"
    );
    kani::cover!(
        !trailing_ret && usize::from(arg0 as u8) + 1 == usize::from(max_regs),
        "Throw terminates a chunk with its highest register"
    );
    kani::cover!(
        trailing_ret && payload != 0 && usize::from(arg0 as u8) + 1 == usize::from(max_regs),
        "Throw before a return accepts nonzero payload and highest register"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext_mov_ret
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_iter_step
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
    super::const_arrays::verify_switch,
    crate::compiler::verify::proof::stub_verify_switch
)]
#[kani::stub(
    super::const_arrays::is_strict_key,
    crate::compiler::verify::proof::stub_is_strict_key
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
fn prove_ext_iter_step_chunk() {
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let hdr = with_op!(
        encode_abx(Opcode::Ext, ExtOp::IterStep as u8, arg0),
        Opcode::Ext
    );
    let code = Box::new([
        hdr,
        payload,
        with_op!(encode_abx(Opcode::Mov, 0, 0), Opcode::Mov),
        with_op!(ret_undef(), Opcode::Return),
    ]);
    let body = ChunkBody {
        max_regs,
        code,
        ..ChunkBody::default()
    };
    EXT_MOV_RET_STEP.store(0, Ordering::Relaxed);
    let res = super::verify_chunk(&body);
    kani::assume(res.is_ok());
    let limit = usize::from(max_regs);
    let val_reg = usize::from(arg0 as u8);
    let iter_reg = usize::from(arg0 >> 8);
    let target = 2i64 + crate::compiler::bytecode::decode::sign_extend_24(payload);
    assert!(val_reg < limit, "IterStep value register out of bounds");
    assert!(
        iter_reg + 2 < limit,
        "IterStep iterator register range out of bounds"
    );
    assert!(
        target == 0 || target == 2 || target == 3,
        "IterStep target must land on a real instruction boundary"
    );
    if (payload & ITER_STEP_SKIP_DONE) != 0 {
        assert!(
            target == 2,
            "IterStep skip-done target and successor must both be boundaries"
        );
    }
    kani::cover!(
        (payload & ITER_STEP_SKIP_DONE) == 0 && target == 0 && iter_reg + 3 == limit,
        "IterStep accepts target zero at the highest iterator register range"
    );
    kani::cover!(
        (payload & ITER_STEP_SKIP_DONE) != 0 && target == 2,
        "IterStep skip-done requires target two and successor three"
    );
    kani::cover!(
        iter_reg == 255 && limit == 258,
        "IterStep accepts a wide iterator register frame"
    );
    kani::cover!(
        (payload >> 24) == 4 && target == 2,
        "IterStep accepts cursor tag high byte with skip-done clear"
    );
    core::mem::forget(body);
}
