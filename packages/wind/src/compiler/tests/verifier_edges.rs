// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier and swap edge cases that reject malformed chunks without panicking.

use crate::compiler::bytecode::{
    ChunkBody, Opcode, RETURN_ITER_RESULT, encode_abc, encode_abci, encode_abx,
};
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};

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
