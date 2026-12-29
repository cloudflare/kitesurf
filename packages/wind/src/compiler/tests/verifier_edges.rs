// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier and swap edge cases that reject malformed chunks without panicking.

use crate::atom::Atom;
use crate::compiler::bytecode::decode::{instruction_words, jump_target};
use crate::compiler::verify::verify_recorded_jumps;
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};
use crate::value::{ChunkId, ShapeId, Value};

fn returning(code: Vec<u32>) -> ChunkBody {
    ChunkBody {
        max_regs: 1,
        ..ChunkBody::default()
    }
}

#[test]
fn close_upvals_accepts_no_fast_reg_sentinel_only_with_a_wide_start() {
    let close = |arg0: u16, payload: u32, max_regs: u16| ChunkBody {
        max_regs,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::CloseUpvals as u8, arg0),
            payload,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    let sentinel = u16::from(crate::compiler::bytecode::NO_FAST_REG);
    let wide = u32::from(crate::compiler::bytecode::WIDE_SLOT_BASE);
    assert!(verify_chunk(&close(sentinel, wide, 255)).is_ok());
    assert!(verify_chunk(&close(sentinel, wide, 1)).is_ok());
    assert!(verify_chunk(&close(sentinel, 0, 255)).is_err());
    assert!(verify_chunk(&close(254, wide, 255)).is_ok());
    assert!(verify_chunk(&close(254, wide, 254)).is_err());
    assert!(verify_chunk(&close(256, wide, 255)).is_err());
    assert!(verify_chunk(&close(sentinel, 1, 255)).is_err());
}

#[test]
fn switch_tables_reject_backward_jumps() {
    let mut code = vec![encode_abx(Opcode::LoadSmi, 0, 0); 8];
    code.push(encode_abx(Opcode::Switch, 0, 0));
    code.push(0);
    code.push(encode_sjx(Opcode::Jmp, 0));
    code.push(encode_sjx(Opcode::Jmp, 0));
    code.push(encode_abx(Opcode::Return, 0, 0));
    let forward = ChunkBody {
        max_regs: 1,
        consts: vec![Value::from_i32(1)],
        code: code.into_boxed_slice(),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&forward).is_ok());

    let mut backward_code = vec![encode_abx(Opcode::LoadSmi, 0, 0); 8];
    backward_code.push(encode_abx(Opcode::Switch, 0, 0));
    backward_code.push(0);
    backward_code.push(encode_sjx(Opcode::Jmp, -5));
    backward_code.push(encode_sjx(Opcode::Jmp, 0));
    backward_code.push(encode_abx(Opcode::Return, 0, 0));
    let backward = ChunkBody {
        max_regs: 1,
        consts: vec![Value::from_i32(1)],
        code: backward_code.into_boxed_slice(),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&backward).is_err());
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
        let bx = (class << 13) | crate::compiler::bytecode::NEW_OBJECT_PRESIZE;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Filled from the assertion message when the verifier changes on purpose.
const EXPECTED_VERIFY_HASH: u64 = 0xc40a_8c74_1dfc_8e6e;
const MAX_REGS: u16 = 4;

// Operand words above the opcode byte: register, index and jump boundaries.
// 0xFF is past every register and table limit, and the high bytes carry the
// signed deltas -2 and -1 of the three jump encodings.
const OPERANDS: [u32; 24] = [
    0x000000, 0x000001, 0x000002, 0x000003, 0x000004, 0x0000FF, 0x000100, 0x000200, 0x000300,
    0x000400, 0x00FF00, 0x00FE00, 0x010000, 0x020000, 0x030000, 0x040000, 0xFF0000, 0xFE0000,
    0x010101, 0x030303, 0x040404, 0xFFFFFE, 0xFFFFFF, 0xFFFE00,
];

// Second words: zero, small indices, the wide slot base, jump deltas of -2 and
// -1, the IterStep skip-done flag and every byte set.
const PAYLOADS: [u32; 12] = [
    0,
    1,
    2,
    0xFF,
    0x100,
    0xFFFF,
    0x0001_0000,
    0x00FF_0000,
    0x0100_0000,
    0x00FF_FFFE,
    0x00FF_FFFF,
    0xFFFF_FFFF,
];

fn mix_byte(hash: &mut u64, byte: u8) {
    *hash = (*hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
}

fn mix_u32(hash: &mut u64, value: u32) {
    for byte in value.to_le_bytes() {
        mix_byte(hash, byte);
    }
}

fn mix_text(hash: &mut u64, text: &str) {
    mix_u32(hash, text.len() as u32);
    for byte in text.bytes() {
        mix_byte(hash, byte);
    }
}

fn class_def() -> ClassDef {
    ClassDef {
        ctor_child: 0,
        ctor_length: 0,
        name_const: u16::MAX,
        fields_child: u16::MAX,
        flags: 0,
        proto_members: Box::default(),
        static_members: Box::default(),
        proto_shape: ShapeId::EMPTY,
        ctor_shape: ShapeId::EMPTY,
    }
}

/// Tables of two entries each, so index 1 is in range and index 2 is not.
fn probe_body() -> ChunkBody {
    let mut body = ChunkBody {
        max_regs: MAX_REGS,
        ..ChunkBody::default()
    };
    body.consts = vec![Value::from_i32(1), Value::from_i32(2)];
    body.atoms_mut().extend([Atom(1), Atom(2)]);
    body.ics = Box::from([InlineCache::new(Atom(1)), InlineCache::new(Atom(2))]);
    body.upvalues = vec![
        UpvalueDesc {
            is_local: true,
            index: 0,
        },
        UpvalueDesc {
            is_local: true,
            index: 1,
        },
    ];
    body.set_child_chunks(vec![ChunkId::from_index(0), ChunkId::from_index(1)]);
    body.set_const_arrays(Box::from([
        ConstArray::I32(Box::from([1i32])),
        ConstArray::I32(Box::from([2i32])),
    ]));
    body.set_class_defs(Box::from([class_def(), class_def()]));
    body
}

/// Checks that every jump the verifier recorded matches the shared decoder.
fn check_recorded_jumps(body: &ChunkBody) {
    let Ok(jumps) = verify_recorded_jumps(body) else {
        panic!("accepted chunk records its jumps");
    };
    let code = &*body.code;
    let mut seen = 0usize;
    let mut pc = 0usize;
    while pc < code.len() {
        let word = code[pc];
        let mut here = jumps.iter().filter(|&&(from, _)| from == pc);
        let first = here.next().map(|&(_, to)| to);
        assert_eq!(
            first,
            jump_target(code, pc, word),
            "verifier and decoder disagree at pc {pc}, word {word:#010x}"
        );
        // IterStep may record a second target, which the decoder does not report.
        seen += usize::from(first.is_some()) + here.count();
        pc += instruction_words(word);
    }
    assert_eq!(seen, jumps.len(), "a jump starts inside an instruction");
}

fn probe(hash: &mut u64, body: &mut ChunkBody, word: u32, payload: u32) {
    body.code = Box::from([word, payload, encode_abx(Opcode::Return, 0, 0)]);
    mix_u32(hash, word);
    mix_u32(hash, payload);
    match verify_chunk(body) {
        Ok(()) => {
            mix_byte(hash, 0);
            check_recorded_jumps(body);
        }
        Err(error) => {
            mix_byte(hash, 1);
            mix_text(hash, &error.into_message());
        }
    }
}

fn ext_word(sub: u8, operand: u32) -> u32 {
    let arg0 = (operand >> 8) & 0xFFFF;
    u32::from(Opcode::Ext as u8) | (u32::from(sub) << 8) | (arg0 << 16)
}

#[test]
fn instruction_shapes_keep_their_verifier_outcomes() {
    let mut body = probe_body();
    let mut hash = FNV_OFFSET;
    for byte in 0..=u8::MAX {
        for &operand in &OPERANDS {
            for &payload in &PAYLOADS {
                let word = u32::from(byte) | ((operand & 0x00FF_FFFF) << 8);
                probe(&mut hash, &mut body, word, payload);
            }
        }
    }
    for sub in 0..=u8::MAX {
        for &operand in &OPERANDS {
            for &payload in &PAYLOADS {
                probe(&mut hash, &mut body, ext_word(sub, operand), payload);
            }
        }
    }
    assert_eq!(
        hash, EXPECTED_VERIFY_HASH,
        "verifier outcomes hash to {hash:#018x}; update EXPECTED_VERIFY_HASH"
    );
}
