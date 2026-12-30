// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

macro_rules! run_iter_case {
    ($body:expr, $mode:expr, $ext_mode:expr, $mark:expr) => {{
        CALL_ITER_MODE.store($mode, Ordering::Relaxed);
        CALL_ITER_STEP.store(0, Ordering::Relaxed);
        EXT_ITER_MODE.store($ext_mode, Ordering::Relaxed);
        let mut jumps = SmallVec::new();
        super::verify_instructions(&$body, &mut jumps, &mut $mark).is_ok()
    }};
}

macro_rules! run_attack_case {
    ($body:expr, $mode:expr, $ext_mode:expr) => {{
        CALL_ITER_MODE.store($mode, Ordering::Relaxed);
        CALL_ITER_STEP.store(0, Ordering::Relaxed);
        EXT_ITER_MODE.store($ext_mode, Ordering::Relaxed);
        let mut jumps = SmallVec::new();
        super::verify_instructions(&$body, &mut jumps, no_mark).is_ok()
    }};
}

#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call_iter_next
)]
#[kani::stub(
    crate::compiler::bytecode::decode_a,
    crate::compiler::verify::proof::stub_decode_a_iter_valid
)]
#[kani::stub(
    crate::compiler::bytecode::decode_c,
    crate::compiler::verify::proof::stub_decode_c_iter_valid
)]
#[kani::stub(super::verify_ext, crate::compiler::verify::proof::stub_verify_ext_ok)]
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
fn prove_call_iter_next_valid_and_prefix_shape() {
    let max_regs: u16 = kani::any();
    let w2_is_mov: bool = kani::any();
    let w3_is_mov: bool = kani::any();
    let iter_arg0: u16 = kani::any();
    let iter_payload: u32 = kani::any();
    let w2a: u8 = kani::any();
    let w2bx: u16 = kani::any();
    let w3a: u8 = kani::any();
    let w3bx: u16 = kani::any();
    let ca: u8 = kani::any();
    let cb: u8 = kani::any();
    let w0 = with_ext_op!(
        encode_abx(Opcode::Ext, ExtOp::IterStep as u8, iter_arg0),
        ExtOp::IterStep
    );
    let w2_mov = with_op!(encode_abx(Opcode::Mov, w2a, w2bx), Opcode::Mov);
    let w2_lp = with_op!(encode_abx(Opcode::LoadPrim, w2a, w2bx), Opcode::LoadPrim);
    let w3_mov = with_op!(encode_abx(Opcode::Mov, w3a, w3bx), Opcode::Mov);
    let w3_lp = with_op!(encode_abx(Opcode::LoadPrim, w3a, w3bx), Opcode::LoadPrim);
    let call_word = with_op!(
        encode_abc(Opcode::Call, ca, cb, CALL_ITER_NEXT),
        Opcode::Call
    );
    let ret = with_op!(ret_undef(), Opcode::Return);
    let mut bounds = 0u64;
    let mut mark = |pc: usize| bounds |= 1u64 << pc;
    let ok = match (w2_is_mov, w3_is_mov) {
        (true, true) => {
            let body = ChunkBody {
                max_regs,
                code: Box::new([w0, iter_payload, w2_mov, w3_mov, call_word, ret]),
                ..ChunkBody::default()
            };
            let ok = run_iter_case!(body, 0, 0, mark);
            core::mem::forget(body);
            ok
        }
        (true, false) => {
            let body = ChunkBody {
                max_regs,
                code: Box::new([w0, iter_payload, w2_mov, w3_lp, call_word, ret]),
                ..ChunkBody::default()
            };
            let ok = run_iter_case!(body, 1, 0, mark);
            core::mem::forget(body);
            ok
        }
        (false, true) => {
            let body = ChunkBody {
                max_regs,
                code: Box::new([w0, iter_payload, w2_lp, w3_mov, call_word, ret]),
                ..ChunkBody::default()
            };
            let ok = run_iter_case!(body, 2, 0, mark);
            core::mem::forget(body);
            ok
        }
        _ => {
            let body = ChunkBody {
                max_regs,
                code: Box::new([w0, iter_payload, w2_lp, w3_lp, call_word, ret]),
                ..ChunkBody::default()
            };
            let ok = run_iter_case!(body, 3, 0, mark);
            core::mem::forget(body);
            ok
        }
    };
    drop(mark);
    if !w2_is_mov || !w3_is_mov {
        assert!(
            !ok,
            "CALL_ITER_NEXT requires IterStep and two Movs directly before it"
        );
    }
    if ok {
        assert!(
            w2_is_mov && w3_is_mov,
            "accepted CALL_ITER_NEXT must use the valid prefix shape"
        );
        assert!((bounds & (1 << 0)) != 0, "word 0 must be an instruction");
        assert!((bounds & (1 << 1)) == 0, "payload word must not be marked");
        assert!((bounds & (1 << 2)) != 0, "word 2 must be an instruction");
        assert!((bounds & (1 << 3)) != 0, "word 3 must be an instruction");
        assert!((bounds & (1 << 4)) != 0, "word 4 must be an instruction");
        assert!(
            (w0 as u8) == Opcode::Ext as u8 && decode_a(w0) == ExtOp::IterStep as u8,
            "first word must be IterStep"
        );
        assert!(
            (w2_mov as u8) == Opcode::Mov as u8 && (w3_mov as u8) == Opcode::Mov as u8,
            "two words before Call must be Movs"
        );
        let limit = usize::from(max_regs);
        assert!(
            usize::from(w2a) < limit && usize::from(w2bx) < limit,
            "first Mov register out of bounds"
        );
        assert!(
            usize::from(w3a) < limit && usize::from(w3bx) < limit,
            "second Mov register out of bounds"
        );
        assert!(
            usize::from(ca) + usize::from(cb) + 2 <= limit.min(256),
            "Call window exceeds register bounds"
        );
    }
    kani::cover!(
        ok,
        "CALL_ITER_NEXT accepts IterStep and two Movs directly before it"
    );
    kani::cover!(
        !ok && !w2_is_mov && max_regs >= 4,
        "LoadPrim in first Mov slot rejects CALL_ITER_NEXT"
    );
    kani::cover!(
        !ok && !w3_is_mov && max_regs >= 4,
        "LoadPrim in second Mov slot rejects CALL_ITER_NEXT"
    );
}

#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call_iter_next
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_iter_or_nop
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
fn prove_call_iter_next_nop_prefix_shape() {
    let max_regs: u16 = kani::any();
    let w2_is_mov: bool = kani::any();
    let w3_is_mov: bool = kani::any();
    let nop_arg0: u16 = kani::any();
    let nop_payload: u32 = kani::any();
    let w2a: u8 = kani::any();
    let w2bx: u16 = kani::any();
    let w3a: u8 = kani::any();
    let w3bx: u16 = kani::any();
    let ca: u8 = kani::any();
    let cb: u8 = kani::any();
    let w0 = with_ext_op!(
        encode_abx(Opcode::Ext, ExtOp::Nop as u8, nop_arg0),
        ExtOp::Nop
    );
    let w2 = if w2_is_mov {
        with_op!(encode_abx(Opcode::Mov, w2a, w2bx), Opcode::Mov)
    } else {
        with_op!(encode_abx(Opcode::LoadPrim, w2a, w2bx), Opcode::LoadPrim)
    };
    let w3 = if w3_is_mov {
        with_op!(encode_abx(Opcode::Mov, w3a, w3bx), Opcode::Mov)
    } else {
        with_op!(encode_abx(Opcode::LoadPrim, w3a, w3bx), Opcode::LoadPrim)
    };
    let call_word = with_op!(
        encode_abc(Opcode::Call, ca, cb, CALL_ITER_NEXT),
        Opcode::Call
    );
    let body = ChunkBody {
        max_regs,
        code: Box::new([
            w0,
            nop_payload,
            w2,
            w3,
            call_word,
            with_op!(ret_undef(), Opcode::Return),
        ]),
        ..ChunkBody::default()
    };
    let mut bounds = 0u64;
    let mut mark = |pc: usize| bounds |= 1u64 << pc;
    let ok = match (w2_is_mov, w3_is_mov) {
        (true, true) => run_iter_case!(body, 0, 1, mark),
        (true, false) => run_iter_case!(body, 1, 1, mark),
        (false, true) => run_iter_case!(body, 2, 1, mark),
        _ => run_iter_case!(body, 3, 1, mark),
    };
    drop(mark);
    assert!(
        !ok,
        "CALL_ITER_NEXT requires IterStep and two Movs directly before it"
    );
    kani::cover!(
        !ok && max_regs >= 4,
        "Ext Nop prefix rejects CALL_ITER_NEXT"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call_iter_next
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_iter_or_nop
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
fn prove_call_iter_next_mov_prefix_shape() {
    let max_regs: u16 = kani::any();
    let w2_is_mov: bool = kani::any();
    let w3_is_mov: bool = kani::any();
    let m0a: u8 = kani::any();
    let m0bx: u16 = kani::any();
    let m1a: u8 = kani::any();
    let m1bx: u16 = kani::any();
    let w2a: u8 = kani::any();
    let w2bx: u16 = kani::any();
    let w3a: u8 = kani::any();
    let w3bx: u16 = kani::any();
    let ca: u8 = kani::any();
    let cb: u8 = kani::any();
    let w0 = with_op!(encode_abx(Opcode::Mov, m0a, m0bx), Opcode::Mov);
    let w1 = with_op!(encode_abx(Opcode::Mov, m1a, m1bx), Opcode::Mov);
    let w2 = if w2_is_mov {
        with_op!(encode_abx(Opcode::Mov, w2a, w2bx), Opcode::Mov)
    } else {
        with_op!(encode_abx(Opcode::LoadPrim, w2a, w2bx), Opcode::LoadPrim)
    };
    let w3 = if w3_is_mov {
        with_op!(encode_abx(Opcode::Mov, w3a, w3bx), Opcode::Mov)
    } else {
        with_op!(encode_abx(Opcode::LoadPrim, w3a, w3bx), Opcode::LoadPrim)
    };
    let call_word = with_op!(
        encode_abc(Opcode::Call, ca, cb, CALL_ITER_NEXT),
        Opcode::Call
    );
    let body = ChunkBody {
        max_regs,
        code: Box::new([
            w0,
            w1,
            w2,
            w3,
            call_word,
            with_op!(ret_undef(), Opcode::Return),
        ]),
        ..ChunkBody::default()
    };
    let mut bounds = 0u64;
    let mut mark = |pc: usize| bounds |= 1u64 << pc;
    let ok = match (w2_is_mov, w3_is_mov) {
        (true, true) => run_iter_case!(body, 4, 0, mark),
        (true, false) => run_iter_case!(body, 5, 0, mark),
        (false, true) => run_iter_case!(body, 6, 0, mark),
        _ => run_iter_case!(body, 7, 0, mark),
    };
    drop(mark);
    assert!(
        !ok,
        "CALL_ITER_NEXT requires IterStep and two Movs directly before it"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(9)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_call_iter_next
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_iter_or_nop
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
fn prove_call_iter_next_forged_and_short_rejected() {
    let attack: u8 = kani::any();
    kani::assume(attack <= 5);
    let max_regs: u16 = kani::any();
    let iter_arg0: u16 = kani::any();
    let iter_payload: u32 = kani::any();
    let nop_arg0: u16 = kani::any();
    let lp_a: u8 = kani::any();
    let lp_bx: u16 = kani::any();
    let m1a: u8 = kani::any();
    let m1bx: u16 = kani::any();
    let m2a: u8 = kani::any();
    let m2bx: u16 = kani::any();
    let ca: u8 = kani::any();
    let cb: u8 = kani::any();
    let ret = with_op!(ret_undef(), Opcode::Return);
    let mov1 = with_op!(encode_abx(Opcode::Mov, m1a, m1bx), Opcode::Mov);
    let mov2 = with_op!(encode_abx(Opcode::Mov, m2a, m2bx), Opcode::Mov);
    let load_prim = with_op!(encode_abx(Opcode::LoadPrim, lp_a, lp_bx), Opcode::LoadPrim);
    let ext_iter = with_ext_op!(
        encode_abx(Opcode::Ext, ExtOp::IterStep as u8, iter_arg0),
        ExtOp::IterStep
    );
    let ext_nop = with_ext_op!(
        encode_abx(Opcode::Ext, ExtOp::Nop as u8, nop_arg0),
        ExtOp::Nop
    );
    let call = with_op!(
        encode_abc(Opcode::Call, ca, cb, CALL_ITER_NEXT),
        Opcode::Call
    );
    let code: Box<[u32]> = match attack {
        0 => Box::new([call, ret]),
        1 => Box::new([mov1, call, ret]),
        2 => Box::new([mov1, mov2, call, ret]),
        3 => Box::new([ext_iter, iter_payload, mov1, call, ret]),
        4 => Box::new([ext_nop, ext_iter, load_prim, mov1, mov2, call, ret]),
        _ => Box::new([ext_iter, iter_payload, load_prim, mov1, mov2, call, ret]),
    };
    let body = ChunkBody {
        max_regs,
        code,
        ..ChunkBody::default()
    };
    let ok = match attack {
        0 => run_attack_case!(body, 8, 0),
        1 => run_attack_case!(body, 9, 0),
        2 => run_attack_case!(body, 10, 0),
        3 => run_attack_case!(body, 11, 0),
        4 => run_attack_case!(body, 12, 1),
        _ => run_attack_case!(body, 12, 0),
    };
    assert!(
        !ok,
        "forged and short CALL_ITER_NEXT prefixes must be rejected"
    );
    kani::cover!(
        !ok && attack == 4 && max_regs >= 4 && ca == 0 && cb == 0,
        "forged IterStep payload before CALL_ITER_NEXT is rejected"
    );
    kani::cover!(
        !ok && attack == 5 && max_regs >= 4 && ca == 0 && cb == 0,
        "IterStep too far before CALL_ITER_NEXT is rejected"
    );
    core::mem::forget(body);
}
