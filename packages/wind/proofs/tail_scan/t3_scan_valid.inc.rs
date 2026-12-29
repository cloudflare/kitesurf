// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_scan
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_scan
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
fn prove_scan_valid_real_verify_ext() {
    let shape: u8 = kani::any();
    kani::assume(shape <= 7);
    let flags_raw: u16 = kani::any();
    let flags = ChunkFlags(flags_raw);
    let (res, scanned) = match shape {
        0 => {
            SCAN_MODE.store(0, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([with_op!(ret_undef(), Opcode::Return)]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(0, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        1 => {
            SCAN_MODE.store(1, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(
                        encode_abc(Opcode::KeepArguments, 0, 0, 0),
                        Opcode::KeepArguments
                    ),
                    with_op!(ret_undef(), Opcode::Return),
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(5, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        2 => {
            SCAN_MODE.store(2, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(
                        encode_abc(Opcode::ApplyArguments, 0, 0, 0),
                        Opcode::ApplyArguments
                    ),
                    with_op!(ret_undef(), Opcode::Return),
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(2, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        3 => {
            SCAN_MODE.store(3, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(encode_abx(Opcode::Ext, ExtOp::Await as u8, 0), Opcode::Ext),
                    0,
                    with_op!(ret_undef(), Opcode::Return),
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(3, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        4 => {
            SCAN_MODE.store(3, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(1, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(
                        encode_abx(Opcode::Ext, ExtOp::GetNewTarget as u8, 0),
                        Opcode::Ext
                    ),
                    0,
                    with_op!(ret_undef(), Opcode::Return),
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(3, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        5 => {
            SCAN_MODE.store(3, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(2, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(
                        encode_abx(
                            Opcode::Ext,
                            ExtOp::CallDirectEval as u8,
                            u16::from(SCOPE_FROM_CLOSURE) << 8,
                        ),
                        Opcode::Ext
                    ),
                    0,
                    with_op!(ret_undef(), Opcode::Return),
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(3, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        6 => {
            SCAN_MODE.store(4, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(3, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(encode_abx(Opcode::Ext, ExtOp::Throw as u8, 0), Opcode::Ext),
                    0,
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(4, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
        _ => {
            SCAN_MODE.store(4, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            EXT_SCAN_MODE.store(0, Ordering::Relaxed);
            let body = ChunkBody {
                max_regs: 4,
                consts: vec![Value::UNDEFINED],
                flags,
                code: Box::new([
                    with_op!(encode_abx(Opcode::Ext, ExtOp::Await as u8, 0), Opcode::Ext),
                    0,
                ]),
                ..ChunkBody::default()
            };
            let mut jumps = SmallVec::new();
            let res = super::verify_instructions(&body, &mut jumps, no_mark);
            SCAN_MODE.store(4, Ordering::Relaxed);
            SCAN_STEP.store(0, Ordering::Relaxed);
            let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
            core::mem::forget(body);
            (res, scanned)
        }
    };
    if res.is_ok() {
        assert!(scanned.is_some(), "accepted chunk must scan as safe");
        if flags.has(ChunkFlags::SCAN_VALID) {
            let bits = scanned.unwrap();
            assert!(
                ((flags.0 >> 11) & 0b111) as u8 == bits,
                "cached scan bits must match scanned bytecode"
            );
        }
    }
    if scanned.is_none() {
        assert!(
            res.is_err(),
            "chunk ending that cannot run must be rejected"
        );
    }
    if flags.has(ChunkFlags::SCAN_VALID)
        && scanned.is_some_and(|s| ((flags.0 >> 11) & 0b111) as u8 != s)
    {
        assert!(res.is_err(), "stale cached scan bits must be rejected");
    }
    kani::cover!(
        res.is_ok()
            && flags.has(ChunkFlags::SCAN_VALID)
            && shape == 5
            && ((flags.0 >> 11) & 0b111) == 5,
        "CallDirectEval accepts SCAN_VALID with new-target and extra-args bits"
    );
    kani::cover!(
        res.is_ok() && !flags.has(ChunkFlags::SCAN_VALID) && shape == 3,
        "Await accepts a chunk without SCAN_VALID"
    );
    kani::cover!(
        res.is_err()
            && flags.has(ChunkFlags::SCAN_VALID)
            && shape == 1
            && ((flags.0 >> 11) & 0b111) != 4,
        "KeepArguments rejects stale SCAN_VALID bits"
    );
}

#[kani::proof]
#[kani::unwind(5)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext_or_ret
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
fn prove_scan_ext_all_bytes_agreement() {
    let raw1: u8 = kani::any();
    let raw2: u8 = kani::any();
    let flags_raw: u16 = kani::any();
    let bits = crate::compiler::bytecode::entry::scan_ext(raw1);
    let expect_await = raw1 == ExtOp::Await as u8;
    let expect_new_target = raw1 == ExtOp::CallDirectEval as u8
        || raw1 == ExtOp::GetNewTarget as u8
        || raw1 == ExtOp::SuperConstruct as u8;
    let expect_extra_args = raw1 == ExtOp::CallDirectEval as u8
        || raw1 == ExtOp::CreateArguments as u8
        || raw1 == ExtOp::RestParams as u8
        || raw1 == ExtOp::GetArgumentsLength as u8
        || raw1 == ExtOp::GetArgument as u8
        || raw1 == ExtOp::CallSpread as u8
        || raw1 == ExtOp::ConstructSpread as u8;
    assert_eq!(
        (bits & crate::compiler::bytecode::entry::SCAN_AWAIT) != 0,
        expect_await,
        "scan_ext AWAIT bit must match Await"
    );
    assert_eq!(
        (bits & crate::compiler::bytecode::entry::SCAN_NEW_TARGET) != 0,
        expect_new_target,
        "scan_ext NEW_TARGET bit must match new-target opcodes"
    );
    assert_eq!(
        (bits & crate::compiler::bytecode::entry::SCAN_EXTRA_ARGS) != 0,
        expect_extra_args,
        "scan_ext EXTRA_ARGS bit must match extra-args opcodes"
    );
    assert!(bits & !0b111 == 0, "scan_ext must only return scan bits");
    let round = crate::compiler::bytecode::entry::flags_from_scan(bits);
    assert_eq!(
        round,
        ChunkFlags::SCAN_VALID | ((u16::from(bits & 0b111)) << 11),
        "flags_from_scan must pack scan bits and SCAN_VALID"
    );
    let code = Box::new([
        with_op!(encode_abx(Opcode::Ext, raw1, 0), Opcode::Ext),
        0,
        with_op!(encode_abx(Opcode::Ext, raw2, 0), Opcode::Ext),
        0,
        with_op!(ret_undef(), Opcode::Return),
    ]);
    let body = ChunkBody {
        max_regs: 1,
        flags: ChunkFlags(flags_raw),
        code,
        ..ChunkBody::default()
    };
    EXT_OR_RET_MODE.store(2, Ordering::Relaxed);
    EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
    let mut jumps = SmallVec::new();
    let res = super::verify_instructions(&body, &mut jumps, no_mark);
    EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
    let scanned = crate::compiler::bytecode::entry::scan_code(&body.code);
    let expected_scan = crate::compiler::bytecode::entry::scan_ext(raw1)
        | crate::compiler::bytecode::entry::scan_ext(raw2);
    assert_eq!(
        scanned,
        Some(expected_scan),
        "scan_code must OR both Ext scan bits"
    );
    assert!(
        res.is_ok()
            == (!body.flags.has(ChunkFlags::SCAN_VALID)
                || ((body.flags.0 >> 11) & 0b111) as u8 == expected_scan),
        "verify_instructions scan check must agree with scan_code"
    );
    kani::cover!(
        scanned
            == Some(
                crate::compiler::bytecode::entry::SCAN_NEW_TARGET
                    | crate::compiler::bytecode::entry::SCAN_AWAIT
                    | crate::compiler::bytecode::entry::SCAN_EXTRA_ARGS
            )
            && res.is_ok()
            && body.flags.has(ChunkFlags::SCAN_VALID),
        "both Ext scan bits combine to all three flags and verify"
    );
    core::mem::forget(body);
}
