// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier and swap edge cases that reject malformed chunks without panicking.

use crate::compiler::bytecode::{ChunkBody, Opcode, encode_abx};
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};

fn returning(code: Vec<u32>) -> ChunkBody {
    ChunkBody {
        max_regs: 1,
        code,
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
