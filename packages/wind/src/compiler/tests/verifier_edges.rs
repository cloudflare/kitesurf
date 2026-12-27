// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier and swap edge cases that reject malformed chunks without panicking.

use crate::compiler::bytecode::{
    BinaryConstOp, ChunkBody, ExceptionHandler, ExtOp, InlineCache, Opcode, PrimKind,
    RETURN_ITER_RESULT, encode_abc, encode_abci, encode_abx, encode_sjx,
};
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};
use crate::value::Value;

fn returning(code: Vec<u32>) -> ChunkBody {
    ChunkBody {
        max_regs: 1,
        code: code.into_boxed_slice(),
        ..ChunkBody::default()
    }
}

#[test]
fn neg_and_not_check_the_full_operand_width() {
    for op in [Opcode::Neg, Opcode::Not] {
        let valid = returning(vec![encode_abx(op, 0, 0), encode_abx(Opcode::Return, 0, 0)]);
        assert!(verify_chunk(&valid).is_ok(), "{op:?}");
        let bad = returning(vec![
            encode_abx(op, 0, 0x0500),
            encode_abx(Opcode::Return, 0, 0),
        ]);
        assert!(verify_chunk(&bad).is_err(), "{op:?}");
    }
}

#[test]
fn deserialize_rejects_a_huge_payload_length_without_overflow() {
    let mut bytes = serialize_chunk(&ChunkBody::default());
    bytes[6..10].copy_from_slice(&0xFFFF_FFF5u32.to_le_bytes());
    assert!(deserialize_chunk(&bytes).is_err());
}

#[test]
fn step_lt_jmp_verifier_rejects_bad_deltas_and_truncation() {
    let valid = ChunkBody {
        max_regs: 3,
        code: Box::from([
            encode_abci(Opcode::LtJmpFalse, 0, 1, 3),
            encode_abx(Opcode::LoadSmi, 2, 0),
            encode_abci(Opcode::StepLtJmp, 0, 1, -1),
            0,
            encode_abx(Opcode::Return, 2, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&valid).is_ok());

    let truncated = ChunkBody {
        max_regs: 2,
        code: Box::from([encode_abci(Opcode::StepLtJmp, 0, 1, -1)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&truncated).is_err());

    let forward = ChunkBody {
        max_regs: 2,
        code: Box::from([
            encode_abci(Opcode::StepLtJmp, 0, 1, 0),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&forward).is_err());

    let underflow_target = ChunkBody {
        max_regs: 2,
        code: Box::from([
            encode_abx(Opcode::LoadSmi, 0, 0),
            encode_abci(Opcode::StepLtJmp, 0, 1, -1),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&underflow_target).is_err());

    let oob_reg = ChunkBody {
        max_regs: 1,
        code: Box::from([
            encode_abci(Opcode::LtJmpFalse, 0, 0, 3),
            encode_abx(Opcode::LoadSmi, 0, 0),
            encode_abci(Opcode::StepLtJmp, 0, 1, -1),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&oob_reg).is_err());
}

#[test]
fn return_iter_result_operand_is_verified() {
    let valid = ChunkBody {
        max_regs: 2,
        code: Box::from([encode_abc(Opcode::Return, 0, 1, RETURN_ITER_RESULT)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&valid).is_ok());
    let bad_b = ChunkBody {
        max_regs: 2,
        code: Box::from([encode_abc(Opcode::Return, 0, 2, RETURN_ITER_RESULT)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&bad_b).is_err());
    let bad_bx = ChunkBody {
        max_regs: 2,
        code: Box::from([encode_abx(Opcode::Return, 0, 2)]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&bad_bx).is_err());
}

#[test]
fn async_iter_ext_opcodes_are_verified() {
    use crate::compiler::bytecode::ExtOp;

    for op in [ExtOp::AsyncIterOpen, ExtOp::AsyncIterStep] {
        let valid = ChunkBody {
            max_regs: 4,
            code: Box::from([
                encode_abx(Opcode::Ext, op as u8, 1 << 8),
                0,
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(verify_chunk(&valid).is_ok(), "{op:?}");
        let bad_regs = ChunkBody {
            max_regs: 3,
            code: Box::from([
                encode_abx(Opcode::Ext, op as u8, 1 << 8),
                0,
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(verify_chunk(&bad_regs).is_err(), "{op:?}");
        let bad_jump = ChunkBody {
            max_regs: 4,
            code: Box::from([
                encode_abx(Opcode::Ext, op as u8, 1 << 8),
                10,
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(verify_chunk(&bad_jump).is_err(), "{op:?}");
    }
}

#[test]
fn for_in_unpack_array_and_skip_done_are_verified() {
    use crate::compiler::bytecode::{ExtOp, ITER_STEP_SKIP_DONE};

    let for_in_start = |max_regs| ChunkBody {
        max_regs,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::ForInStart as u8, 1),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&for_in_start(5)).is_ok());
    assert!(verify_chunk(&for_in_start(4)).is_err());

    let for_in_next = |max_regs| ChunkBody {
        max_regs,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::ForInNext as u8, 1 << 8),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&for_in_next(5)).is_ok());
    assert!(verify_chunk(&for_in_next(4)).is_err());

    let unpack = |max_regs, payload| ChunkBody {
        max_regs,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::UnpackArray as u8, 1 << 8),
            payload,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&unpack(3, 2 << 24)).is_ok());
    assert!(verify_chunk(&unpack(3, 0)).is_err());
    assert!(verify_chunk(&unpack(2, 2 << 24)).is_err());
    assert!(verify_chunk(&unpack(3, (2 << 24) | 10)).is_err());

    let skip_done_ok = ChunkBody {
        max_regs: 4,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::IterStep as u8, 1 << 8),
            ITER_STEP_SKIP_DONE,
            encode_abx(Opcode::JmpIfTrue, 3, 0),
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&skip_done_ok).is_ok());

    let skip_done_mid_ext = ChunkBody {
        max_regs: 4,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::IterStep as u8, 1 << 8),
            ITER_STEP_SKIP_DONE,
            encode_abx(Opcode::Ext, ExtOp::Nop as u8, 0),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&skip_done_mid_ext).is_err());
}

#[test]
fn new_object_verifies_five_slab_classes_and_rejects_higher() {
    for class in 0..=7u16 {
        let chunk = ChunkBody {
            max_regs: 1,
            code: Box::from([
                encode_abx(Opcode::NewObject, 0, class << 13),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert_eq!(verify_chunk(&chunk).is_ok(), class <= 4, "class {class}");
    }
    for (class, ok) in [(2u16, true), (5, false)] {
        let bx = (class << 13) | crate::compiler::bytecode::NEW_OBJECT_PRESIZE;
        let chunk = ChunkBody {
            max_regs: 1,
            code: Box::from([
                encode_abx(Opcode::NewObject, 0, bx),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert_eq!(verify_chunk(&chunk).is_ok(), ok, "class {class}");
    }
}

#[test]
fn inlined_one_word_verifier_checks_and_heap_boundary_spill() {
    let body = |max_regs: u16, code: Vec<u32>| ChunkBody {
        max_regs,
        code: code.into_boxed_slice(),
        ..ChunkBody::default()
    };
    let ret = encode_abx(Opcode::Return, 0, 0);
    let reject = |chunk: ChunkBody| assert!(verify_chunk(&chunk).is_err());
    reject(body(2, vec![encode_abx(Opcode::Mov, 2, 0), ret]));
    reject(body(2, vec![encode_abx(Opcode::Mov, 0, 2), ret]));
    reject(body(2, vec![encode_abc(Opcode::Add, 0, 1, 2), ret]));
    reject(body(2, vec![encode_abc(Opcode::AddIntImm, 0, 2, 1), ret]));
    let mut load_const = body(2, vec![encode_abx(Opcode::LoadConst, 2, 0), ret]);
    load_const.consts = vec![crate::value::Value::from_i32(1)];
    reject(load_const);
    reject(body(
        2,
        vec![
            encode_abx(Opcode::LoadPrim, 0, PrimKind::This as u16 + 1),
            ret,
        ],
    ));
    reject(body(
        2,
        vec![encode_abc(Opcode::Return, 0, 2, RETURN_ITER_RESULT)],
    ));
    reject(body(2, vec![encode_abc(Opcode::Call, 1, 1, 0), ret]));
    reject(body(2, vec![encode_abc(Opcode::Construct, 1, 1, 0), ret]));
    reject(body(2, vec![encode_abx(Opcode::JmpIfFalse, 2, 0), ret]));
    reject(body(2, vec![encode_abci(Opcode::LtJmpFalse, 0, 2, 0), ret]));

    reject(body(2, vec![encode_abx(Opcode::LoadConst, 0, 0), ret]));
    reject(body(2, vec![encode_abc(Opcode::GetPropIc, 0, 0, 0), ret]));
    reject(body(2, vec![encode_abx(Opcode::GetGlobalIc, 0, 0), ret]));
    reject(body(2, vec![encode_abx(Opcode::GetUpval, 0, 0), ret]));
    reject(body(
        2,
        vec![encode_abc(Opcode::CallMethodIc, 0, 0, 0), ret],
    ));
    let mut private = body(2, vec![ret]);
    private.ic_atoms = Box::from([InlineCache::private(0).atom]);
    reject(private);

    let mut code = vec![encode_abx(Opcode::LoadSmi, 0, 0); 520];
    code.push(encode_abx(Opcode::Ext, ExtOp::Nop as u8, 0));
    code.push(0);
    code.push(encode_sjx(Opcode::Jmp, 0));
    code.push(ret);
    assert!(verify_chunk(&body(1, code.clone())).is_ok());
    code[522] = encode_sjx(Opcode::Jmp, -2);
    assert!(verify_chunk(&body(1, code)).is_err());
}

#[test]
fn copy_data_props_verifies_fused_modes_and_rejects_invalid() {
    let make = |mode: u16, excluded: u32| ChunkBody {
        max_regs: 3,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::CopyDataProps as u8, mode << 8),
            1 | (excluded << 8),
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&make(0, 0)).is_ok());
    assert!(verify_chunk(&make(0, 2)).is_ok());
    for mode in 1..=5 {
        assert!(verify_chunk(&make(mode, 0)).is_ok(), "mode {mode}");
        assert!(verify_chunk(&make(mode, 2)).is_err(), "mode {mode} excl");
    }
    assert!(verify_chunk(&make(6, 0)).is_err());
}

#[test]
fn verify_split_handles_63_64_and_512_word_boundaries_and_damage() {
    let make = |len: usize| {
        let mut code = vec![encode_abx(Opcode::LoadSmi, 0, 0); len - 1];
        code.push(encode_abx(Opcode::Return, 0, 0));
        ChunkBody {
            max_regs: 1,
            code: code.into_boxed_slice(),
            ..ChunkBody::default()
        }
    };
    for len in [63usize, 64, 512] {
        assert!(verify_chunk(&make(len)).is_ok(), "len {len}");
    }
    for len in [63usize, 64] {
        let binary = |payload: u32, sub: u8, consts: Vec<Value>| {
            let mut code = vec![encode_abx(Opcode::LoadSmi, 0, 0); len - 3];
            code.push(encode_abc(Opcode::BinaryConst, 0, 0, sub));
            code.push(payload);
            code.push(encode_abx(Opcode::Return, 0, 0));
            ChunkBody {
                max_regs: 1,
                code: code.into_boxed_slice(),
                consts,
                ..ChunkBody::default()
            }
        };
        let ok = binary(0, BinaryConstOp::Add as u8, vec![Value::from_i32(1)]);
        assert!(verify_chunk(&ok).is_ok(), "valid binary len {len}");
        let mut jump_payload = binary(0, BinaryConstOp::Add as u8, vec![Value::from_i32(1)]);
        let mut code = jump_payload.code.into_vec();
        code[0] = encode_sjx(Opcode::Jmp, (len as i32 - 2) - 1);
        jump_payload.code = code.into_boxed_slice();
        assert!(
            verify_chunk(&jump_payload).is_err(),
            "jump payload len {len}"
        );
        let mut jump_oob = make(len);
        let mut code = jump_oob.code.into_vec();
        code[0] = encode_sjx(Opcode::Jmp, len as i32);
        jump_oob.code = code.into_boxed_slice();
        assert!(verify_chunk(&jump_oob).is_err(), "jump oob len {len}");
        let mut truncated = make(len);
        let mut code = truncated.code.into_vec();
        code[len - 1] = encode_abc(Opcode::BinaryConst, 0, 0, BinaryConstOp::Add as u8);
        truncated.code = code.into_boxed_slice();
        assert!(verify_chunk(&truncated).is_err(), "truncated len {len}");
        let invalid_sub = binary(0, 0x7F, vec![Value::from_i32(1)]);
        assert!(verify_chunk(&invalid_sub).is_err(), "invalid sub len {len}");
        let oob_const = binary(0, BinaryConstOp::Add as u8, Vec::new());
        assert!(verify_chunk(&oob_const).is_err(), "const index len {len}");
        let mut new_object = make(len);
        let mut code = new_object.code.into_vec();
        code[0] = encode_abx(Opcode::NewObject, 0, 5 << 13);
        new_object.code = code.into_boxed_slice();
        assert!(verify_chunk(&new_object).is_err(), "new object len {len}");
        let mut body_start = binary(0, BinaryConstOp::Add as u8, vec![Value::from_i32(1)]);
        body_start.set_body_start((len - 2) as u32);
        assert!(verify_chunk(&body_start).is_err(), "body start len {len}");
        let mut handler = binary(0, BinaryConstOp::Add as u8, vec![Value::from_i32(1)]);
        handler.set_handlers(Box::from([ExceptionHandler {
            try_start: (len - 2) as u32,
            try_end: (len - 1) as u32,
            handler_pc: (len - 1) as u32,
            catch_reg: 0,
            is_finally: false,
        }]));
        assert!(verify_chunk(&handler).is_err(), "handler len {len}");
    }
}
