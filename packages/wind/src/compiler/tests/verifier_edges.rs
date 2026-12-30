// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verifier and swap edge cases that reject malformed chunks without panicking.

use alloc::vec;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::decode::{instruction_words, jump_target};
use crate::compiler::bytecode::{
    BinaryConstOp, CALL_ITER_NEXT, ChunkBody, ChunkFlags, ClassDef, ConstArray, ExceptionHandler,
    ExtOp, IcKind, InlineCache, Opcode, PicEntry, PicTable, PrimKind, RETURN_ITER_RESULT,
    UpvalueDesc, VerifiedChunkBody, encode_abc, encode_abci, encode_abx, encode_sjx,
};
use crate::compiler::verify::verify_recorded_jumps;
use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};
use crate::value::{ChunkId, ShapeId, Value};

fn returning(code: Vec<u32>) -> ChunkBody {
    ChunkBody {
        max_regs: 1,
        code: code.into_boxed_slice(),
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

    let bad_for_in_obj = ChunkBody {
        max_regs: 5,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::ForInStart as u8, 5 << 8),
            0,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&bad_for_in_obj).is_err());

    let bad_for_in_jump = ChunkBody {
        max_regs: 5,
        code: Box::from([
            encode_abx(Opcode::Ext, ExtOp::ForInStart as u8, 1),
            100,
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    assert!(verify_chunk(&bad_for_in_jump).is_err());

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

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Filled from the assertion message when the verifier changes on purpose.
const EXPECTED_VERIFY_HASH: u64 = 0xb8d4_0a7b_1eaa_2136;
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

#[test]
fn verified_chunk_body_rejects_stale_scan_flags() {
    let make = |max_regs: u16, code: Vec<u32>, flags: u16| ChunkBody {
        max_regs,
        flags: ChunkFlags(flags),
        code: code.into_boxed_slice(),
        ..ChunkBody::default()
    };
    let ret = encode_abx(Opcode::Return, 0, 0);
    let ext = |op: ExtOp| encode_abx(Opcode::Ext, op as u8, 0);
    let await_code = vec![ext(ExtOp::Await), 0, ret];
    assert!(
        VerifiedChunkBody::verify(make(2, await_code.clone(), ChunkFlags::SCAN_VALID)).is_err()
    );
    assert!(
        VerifiedChunkBody::verify(make(
            2,
            await_code.clone(),
            ChunkFlags::SCAN_VALID | ChunkFlags::SCAN_AWAIT,
        ))
        .is_ok()
    );
    assert!(VerifiedChunkBody::verify(make(2, await_code, 0)).is_ok());

    let new_target_code = vec![ext(ExtOp::GetNewTarget), 0, ret];
    assert!(
        VerifiedChunkBody::verify(make(2, new_target_code.clone(), ChunkFlags::SCAN_VALID))
            .is_err()
    );
    assert!(
        VerifiedChunkBody::verify(make(
            2,
            new_target_code,
            ChunkFlags::SCAN_VALID | ChunkFlags::SCAN_NEW_TARGET,
        ))
        .is_ok()
    );

    let extra_code = vec![encode_abc(Opcode::KeepArguments, 0, 0, 0), ret];
    assert!(
        VerifiedChunkBody::verify(make(2, extra_code.clone(), ChunkFlags::SCAN_VALID)).is_err()
    );
    assert!(
        VerifiedChunkBody::verify(make(
            2,
            extra_code,
            ChunkFlags::SCAN_VALID | ChunkFlags::SCAN_EXTRA_ARGS,
        ))
        .is_ok()
    );

    assert!(
        VerifiedChunkBody::verify(make(
            1,
            vec![ret],
            ChunkFlags::SCAN_VALID | ChunkFlags::SCAN_AWAIT,
        ))
        .is_err()
    );
    assert!(
        VerifiedChunkBody::verify(make(
            1,
            vec![encode_abx(Opcode::Mov, 0, 0)],
            ChunkFlags::SCAN_VALID,
        ))
        .is_err()
    );
}

#[test]
fn call_iter_next_requires_preceding_iter_step_and_two_movs() {
    let body = |max_regs: u16, code: Vec<u32>| ChunkBody {
        max_regs,
        code: code.into_boxed_slice(),
        ..ChunkBody::default()
    };
    let ret = encode_abx(Opcode::Return, 0, 0);
    let step = encode_abx(Opcode::Ext, ExtOp::IterStep as u8, 1 << 8);
    let call = encode_abc(Opcode::Call, 3, 0, CALL_ITER_NEXT);
    let forged = body(
        4,
        vec![
            encode_abx(Opcode::Ext, ExtOp::Nop as u8, 0),
            0,
            encode_abx(Opcode::Ext, ExtOp::IterStep as u8, 0xFFFF),
            encode_abx(Opcode::LoadPrim, 0, 0),
            encode_abx(Opcode::Mov, 0, 0),
            encode_abx(Opcode::Mov, 1, 0),
            encode_abc(Opcode::Call, 0, 0, CALL_ITER_NEXT),
            ret,
        ],
    );
    assert!(verify_chunk(&forged).is_err());
    let at_zero = body(2, vec![encode_abc(Opcode::Call, 0, 0, CALL_ITER_NEXT), ret]);
    assert!(verify_chunk(&at_zero).is_err());
    let no_second_mov = body(
        5,
        vec![
            step,
            3,
            encode_abx(Opcode::LoadPrim, 3, 0),
            encode_abx(Opcode::Mov, 4, 1),
            call,
            ret,
        ],
    );
    assert!(verify_chunk(&no_second_mov).is_err());
    let no_first_mov = body(
        5,
        vec![
            step,
            3,
            encode_abx(Opcode::Mov, 3, 2),
            encode_abx(Opcode::LoadPrim, 4, 0),
            call,
            ret,
        ],
    );
    assert!(verify_chunk(&no_first_mov).is_err());
    let valid = body(
        5,
        vec![
            step,
            3,
            encode_abx(Opcode::Mov, 3, 2),
            encode_abx(Opcode::Mov, 4, 1),
            call,
            ret,
        ],
    );
    assert!(verify_chunk(&valid).is_ok());
}

#[test]
fn verify_rejects_malformed_pic_entries() {
    let check = |table: PicTable, ok: bool| {
        let body = ChunkBody {
            max_regs: 1,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ics: Box::from([InlineCache::with_fields(
                Atom(1),
                ShapeId::EMPTY,
                0,
                IcKind::Polymorphic as u32,
            )]),
            pics: Box::from([table]),
            ..ChunkBody::default()
        };
        assert_eq!(VerifiedChunkBody::verify(body).is_ok(), ok);
    };
    let table_with = |kind: u32, meta: u32, slot: u32| {
        let mut table = PicTable::default();
        let aux = kind | (meta << 8);
        table.set_entry(0, PicEntry::new(ShapeId(1), slot, aux));
        table
    };
    let reject = |table: PicTable| check(table, false);
    let accept = |table: PicTable| check(table, true);

    for raw in [20u32, 255] {
        reject(table_with(raw, 0, 0));
    }
    for kind in [
        IcKind::Polymorphic,
        IcKind::Megamorphic,
        IcKind::HostDirect,
        IcKind::StringMember,
        IcKind::NumberMember,
        IcKind::ProtoShortcut,
        IcKind::OwnShortcut,
        IcKind::ProtoMethod,
    ] {
        reject(table_with(kind as u32, 0, 0));
    }
    reject(table_with(IcKind::Uninitialized as u32, 1, 0));
    reject(table_with(IcKind::OwnInline as u32, 0, 0x8000));
    reject(table_with(IcKind::OwnInline as u32, 2, 0));
    reject(table_with(IcKind::OwnOverflow as u32, 0, 0x1_0000));
    reject(table_with(
        IcKind::OwnOverflow as u32,
        0,
        (1 << 31) | 0x1_0000,
    ));
    reject(table_with(IcKind::OwnOverflow as u32, 2, 0));
    reject(table_with(IcKind::ProtoConst as u32, 0x1_0000, 0));
    reject(table_with(IcKind::TransitionInline as u32, 256, 0));
    reject(table_with(IcKind::TransitionOverflow as u32, 0x1_0000, 0));
    for kind in [
        IcKind::ArrayLength,
        IcKind::StringLength,
        IcKind::Dictionary,
    ] {
        reject(table_with(kind as u32, 1, 0));
        reject(table_with(kind as u32, 0, 1));
    }
    reject(table_with(IcKind::Accessor as u32, 2, 0));
    reject(table_with(IcKind::TypedLength as u32, 3, 0));
    reject(table_with(IcKind::TypedLength as u32, 0, 1));
    reject(table_with(IcKind::OwnAccessor as u32, 2, 0));
    reject(table_with(IcKind::OwnAccessor as u32, 0, 0x1_0000));
    let mut bad_empty = PicTable::default();
    bad_empty.set_entry(
        0,
        PicEntry {
            shape_aux: PicEntry::EMPTY_SHAPE_AUX,
            slot_or_target: 1,
        },
    );
    reject(bad_empty);

    for (kind, meta, slot) in [
        (IcKind::OwnInline, 1, 0x7FFF),
        (IcKind::OwnOverflow, 1, (1 << 31) | 12),
        (IcKind::OwnOverflow, 1, 0x8001),
        (IcKind::ProtoConst, 0xFFFF, 0),
        (IcKind::TransitionInline, 0xFF, 0),
        (IcKind::TransitionOverflow, 600, 0),
        (IcKind::ArrayLength, 0, 0),
        (IcKind::Dictionary, 0, 0),
        (IcKind::Accessor, 1, 0),
        (IcKind::TypedLength, 2, 0),
        (IcKind::OwnAccessor, 1, 5),
    ] {
        accept(table_with(kind as u32, meta, slot));
    }
    let mut string_length = PicTable::default();
    string_length.set_entry(
        0,
        PicEntry::new(ShapeId::EMPTY, 0, IcKind::StringLength as u32),
    );
    accept(string_length);
}

#[test]
fn verify_enforces_ext_operand_bounds_and_widths() {
    let ret = encode_abx(Opcode::Return, 0, 0);
    let ext_body = |max_regs: u16, op: ExtOp, arg0: u16, payload: u32| ChunkBody {
        max_regs,
        code: Box::from([encode_abx(Opcode::Ext, op as u8, arg0), payload, ret]),
        ..ChunkBody::default()
    };
    let check = |body: ChunkBody, ok: bool| assert_eq!(verify_chunk(&body).is_ok(), ok);

    check(ext_body(2, ExtOp::DynamicImport, 0, 2), false);
    check(ext_body(2, ExtOp::DynamicImport, 0, 1), true);
    check(ext_body(2, ExtOp::SuperConstruct, 0, 2 | (1 << 16)), false);
    check(ext_body(2, ExtOp::SuperConstruct, 0, 1 | (1 << 16)), true);
    check(ext_body(3, ExtOp::CallSpread, 0, 3 | (1 << 16)), false);
    check(ext_body(3, ExtOp::CallSpread, 0, 2 | (1 << 16)), true);
    check(ext_body(2, ExtOp::ConstructSpread, 0, 2 | (1 << 16)), false);
    check(ext_body(2, ExtOp::ConstructSpread, 0, 1 | (1 << 16)), true);

    check(ext_body(2, ExtOp::CallSpread, 1, 0), false);
    check(ext_body(256, ExtOp::CallSpread, 255, 0), false);
    check(ext_body(3, ExtOp::CallSpread, 1, 0), true);
    check(ext_body(2, ExtOp::ConstructSpread, 1, 0), true);

    check(
        ext_body(2, ExtOp::RestParams, 0, (1 << 31) | (2 << 8)),
        false,
    );
    check(
        ext_body(2, ExtOp::RestParams, 0, (1 << 31) | (1 << 8)),
        true,
    );
    check(ext_body(2, ExtOp::RestParams, 0, 2 << 8), true);

    for op in [ExtOp::DeleteProp, ExtOp::GetSuperProp] {
        let mut bad = ext_body(2, op, 0, 1 << 24);
        bad.atoms_mut().resize(65_537, Atom(1));
        check(bad, false);
        let mut good = ext_body(2, op, 0, 0xFFFF << 8);
        good.atoms_mut().resize(65_537, Atom(1));
        check(good, true);
    }

    for op in [ExtOp::CreateClass, ExtOp::DefineClass] {
        let make = |payload: u32| {
            let mut body = ext_body(2, op, 0, payload);
            body.set_child_chunks(vec![ChunkId::from_index(0)]);
            if op == ExtOp::DefineClass {
                body.set_class_defs(Box::from([class_def()]));
            }
            body
        };
        check(make(0x0100_0000), false);
        check(make(0xFFFF_0000), true);
        check(make(0x0001_0000), true);
    }
}
