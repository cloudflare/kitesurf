// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![feature(optimize_attribute)]
#![allow(dead_code, unused_imports)]
#![recursion_limit = "512"]

extern crate alloc;

#[path = "support.rs"]
mod support;
pub(crate) use support::{atom, builtins, parser, platform, shape, small_map};

// Extend the shared `vm` support module with the `GlobalBinding` field read by
// `swap::try_stored_word`, without altering the other proof crates.
pub(crate) mod vm {
    pub use crate::support::vm::arguments;

    #[derive(Clone, Copy, Debug)]
    pub struct GlobalBinding {
        pub atom: crate::atom::Atom,
    }
}

#[path = "../src/error.rs"]
pub mod error;
#[path = "../src/tuning.rs"]
mod tuning;
#[path = "../src/value.rs"]
pub mod value;

// Load the real verifier, `VerifiedChunkBody`, and global-unquickening helpers so
// Kani proves the exact production code paths that guard native dispatch.
#[path = "../src/compiler"]
pub mod compiler {
    #[path = "../../proofs/bytecode_shim.rs"]
    pub mod bytecode;

    #[path = "bytecode/verified.rs"]
    pub mod verified;

    mod ic_slots {
        use crate::compiler::bytecode::InlineCache;

        impl InlineCache {
            pub(crate) fn forget_private(&mut self) {
                if let Some(place) = self.private_place() {
                    *self = Self::new(crate::atom::Atom(place | Self::PRIVATE_NAME));
                }
            }
        }
    }

    pub mod swap {
        use crate::compiler::bytecode::{
            ChunkBody, ExtOp, Opcode, decode_a, decode_bx, decode_op, encode_abx,
        };
        use crate::error::{ErrorKind, JsError};
        use crate::vm::GlobalBinding;

        fn corrupt(message: &'static str) -> JsError {
            JsError::from_static(ErrorKind::InternalError, message)
        }

        include!(env!("WIND_SWAP_STORED_WORD"));
    }

    pub mod verify {
        include!(env!("WIND_VERIFY_SRC"));

        pub mod proof {
            use crate::atom::Atom;
            use crate::compiler::bytecode::{
                ChunkBody, ChunkCold, ExceptionHandler, ExtOp, Opcode, RETURN_UNDEFINED, decode_a,
                decode_bx, decode_op, encode_abx, number,
            };
            use crate::compiler::verified::VerifiedChunkBody;

            // Every non-Invalid byte is below `Opcode::COUNT` and distinct from `Invalid`,
            // matching the 71 `number::*` arms checked by `Vm::run_frames`.
            const _: () = {
                let mut byte = 0usize;
                while byte <= u8::MAX as usize {
                    let op = Opcode::from_u8(byte as u8);
                    let valid = (op as u8) != (Opcode::Invalid as u8);
                    let in_range = byte < Opcode::COUNT && byte != Opcode::Invalid as usize;
                    assert!(valid == in_range);
                    byte += 1;
                }
            };

            #[inline(always)]
            fn make_ret() -> u32 {
                encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)
            }

            #[kani::proof]
            fn prove_rewrite_global_word_preserves_valid_opcodes() {
                let word: u32 = kani::any();
                let operand: u16 = kani::any();
                let target_byte: u8 = kani::any();
                let before_op = decode_op(word);
                let before_byte = word as u8;
                kani::assume(before_op != Opcode::Invalid);
                kani::assume(
                    usize::from(before_byte) < Opcode::COUNT
                        && before_byte != Opcode::Invalid as u8,
                );
                if before_op == Opcode::Ext {
                    kani::assume(ExtOp::from_byte(decode_a(word)).is_some());
                }
                kani::assume(
                    target_byte != Opcode::Invalid as u8
                        && usize::from(target_byte) < Opcode::COUNT,
                );
                let reg_before = if before_op == Opcode::Ext {
                    decode_bx(word) as u8
                } else {
                    decode_a(word)
                };
                let out = crate::compiler::swap::rewrite_global_word(
                    word,
                    Opcode::from_u8(target_byte),
                    operand,
                );
                let after_op = decode_op(out);
                let after_byte = out as u8;
                assert!(after_op != Opcode::Invalid);
                assert!(
                    usize::from(after_byte) < Opcode::COUNT && after_byte != Opcode::Invalid as u8
                );
                if after_op == Opcode::Ext {
                    assert!(ExtOp::from_byte(decode_a(out)).is_some());
                }
                let reg_after = if after_op == Opcode::Ext {
                    decode_bx(out) as u8
                } else {
                    decode_a(out)
                };
                assert!(reg_after == reg_before);
                kani::cover!(after_op == Opcode::Ext, "rewrite produces Ext(SetGlobalIc)");
                kani::cover!(
                    after_op == Opcode::GetGlobalIc,
                    "rewrite produces GetGlobalIc"
                );
                kani::cover!(
                    after_op == Opcode::GetGlobalSlot,
                    "rewrite produces GetGlobalSlot"
                );
                kani::cover!(
                    after_op == Opcode::SetGlobalSlot,
                    "rewrite produces SetGlobalSlot"
                );
            }

            macro_rules! dispatch_proof_common {
                ($(#[$meta:meta])* fn $name:ident() $body:block) => {
                    #[kani::proof]
                    $(#[$meta])*
                    #[kani::stub(
                        crate::compiler::bytecode::SpanTable::verify_indexed,
                        crate::compiler::verify::proof::stub_verify_indexed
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
                        super::const_arrays::is_strict_key,
                        crate::compiler::verify::proof::stub_is_strict_key
                    )]
                    #[kani::stub(
                        crate::compiler::bytecode::CompareTest::from_payload,
                        crate::compiler::verify::proof::stub_compare_test_from_payload
                    )]
                    #[kani::stub(
                        crate::compiler::bytecode::decode::sign_extend_24,
                        crate::compiler::verify::proof::stub_sign_extend_24
                    )]
                    #[kani::stub(
                        super::verify_chunk_large,
                        crate::compiler::verify::proof::stub_verify_chunk_large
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
                    #[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
                    #[kani::stub(
                        super::handler_error,
                        crate::compiler::verify::proof::stub_handler_error
                    )]
                    #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
                    fn $name() $body
                };
            }

            dispatch_proof_common! {
                #[kani::unwind(4)]
                #[kani::stub(
                    <smallvec::SmallVec<[(usize, i64); 8]>>::push,
                    crate::compiler::verify::proof::stub_smallvec_push
                )]
                #[kani::stub(
                    super::const_arrays::verify_switch,
                    crate::compiler::verify::proof::stub_verify_switch
                )]
                #[kani::stub(
                    super::verify_ext,
                    crate::compiler::verify::proof::stub_verify_ext_unreachable
                )]
                fn prove_verify_chunk_rejects_invalid_opcode() {
                    let op_byte: u8 = kani::any();
                    kani::assume(
                        op_byte == Opcode::Invalid as u8 || usize::from(op_byte) >= Opcode::COUNT,
                    );
                    let a: u8 = kani::any();
                    let b: u8 = kani::any();
                    let c: u8 = kani::any();
                    let max_regs: u16 = kani::any();
                    let len_choice: u8 = kani::any();
                    kani::assume(len_choice <= 2);
                    let word = u32::from_le_bytes([op_byte, a, b, c]);
                    let code: Box<[u32]> = match len_choice {
                        0 => Box::new([word]),
                        1 => Box::new([word, make_ret()]),
                        _ => Box::new([make_ret(), word, make_ret()]),
                    };
                    let body = ChunkBody {
                        max_regs,
                        code,
                        ..ChunkBody::default()
                    };
                    let res = VerifiedChunkBody::verify(body);
                    assert!(
                        res.is_err(),
                        "VerifiedChunkBody::verify accepted an invalid opcode"
                    );
                    kani::cover!(
                        op_byte == Opcode::Invalid as u8 && max_regs >= 1 && len_choice == 1,
                        "VerifiedChunkBody::verify rejects Opcode::Invalid"
                    );
                    kani::cover!(
                        usize::from(op_byte) >= Opcode::COUNT && max_regs >= 1 && len_choice == 2,
                        "VerifiedChunkBody::verify rejects bytes above Opcode::COUNT"
                    );
                }
            }

            dispatch_proof_common! {
                #[kani::unwind(3)]
                #[kani::stub(
                    <smallvec::SmallVec<[(usize, i64); 8]>>::push,
                    crate::compiler::verify::proof::stub_smallvec_push
                )]
                #[kani::stub(
                    super::const_arrays::verify_switch,
                    crate::compiler::verify::proof::stub_verify_switch
                )]
                #[kani::stub(
                    super::verify_ext,
                    crate::compiler::verify::proof::stub_verify_ext_unreachable
                )]
                fn prove_verify_chunk_checks_handler_pc_and_body_start() {
                    let check_handler: bool = kani::any();
                    let pc_val: u32 = kani::any();
                    let (handlers, body_start): (Box<[ExceptionHandler]>, u32) = if check_handler {
                        (
                            Box::new([ExceptionHandler {
                                try_start: 0,
                                try_end: 2,
                                handler_pc: pc_val,
                                catch_reg: 0,
                                is_finally: false,
                            }]),
                            0,
                        )
                    } else {
                        (Box::default(), pc_val)
                    };
                    let body = ChunkBody {
                        max_regs: 1,
                        code: Box::new([
                            encode_abx(Opcode::SetGlobalSlot, 0, 0),
                            0,
                            make_ret(),
                        ]),
                        cold: Some(Box::new(ChunkCold {
                            atoms: alloc::vec![Atom(7)],
                            handlers,
                            body_start,
                            ..ChunkCold::default()
                        })),
                        ..ChunkBody::default()
                    };
                    let res = VerifiedChunkBody::verify(body);
                    if res.is_ok() {
                        assert!(
                            pc_val == 0 || pc_val == 2,
                            "handler_pc or body_start accepted off-boundary or past end"
                        );
                    }
                    kani::cover!(
                        check_handler && res.is_err() && pc_val == 1,
                        "off-boundary handler_pc rejected"
                    );
                    kani::cover!(
                        check_handler && res.is_err() && pc_val == 3,
                        "past-end handler_pc rejected"
                    );
                    kani::cover!(
                        check_handler && res.is_ok() && pc_val == 2,
                        "boundary handler_pc accepted"
                    );
                    kani::cover!(
                        !check_handler && res.is_err() && pc_val == 1,
                        "off-boundary body_start rejected"
                    );
                    kani::cover!(
                        !check_handler && res.is_ok() && pc_val == 2,
                        "boundary body_start accepted"
                    );
                    core::mem::forget(res);
                }
            }

            dispatch_proof_common! {
                #[kani::unwind(3)]
                #[kani::stub(
                    <smallvec::SmallVec<[(usize, i64); 8]>>::push,
                    crate::compiler::verify::proof::stub_smallvec_push_noop
                )]
                #[kani::stub(
                    super::const_arrays::verify_switch,
                    crate::compiler::verify::proof::stub_verify_switch_ok
                )]
                #[kani::stub(
                    super::verify_ext,
                    crate::compiler::verify::proof::stub_verify_ext_ok
                )]
                #[kani::stub(
                    super::check_window,
                    crate::compiler::verify::proof::stub_check_window_ok
                )]
                fn prove_verify_chunk_requires_terminal_return_or_throw() {
                    let mode: u8 = kani::any();
                    kani::assume(mode <= 2);
                    let op_byte: u8 = kani::any();
                    let ext_op: u8 = kani::any();
                    let a: u8 = kani::any();
                    let b: u8 = kani::any();
                    let c: u8 = kani::any();
                    let max_regs: u16 = kani::any();
                    let code: Box<[u32]> = match mode {
                        0 => Box::new([]),
                        1 => {
                            kani::assume(op_byte != number::Return);
                            Box::new([u32::from_le_bytes([op_byte, a, b, c])])
                        }
                        _ => {
                            kani::assume(ext_op != ExtOp::Throw as u8);
                            Box::new([encode_abx(Opcode::Ext, ext_op, 0), 0])
                        }
                    };
                    let body = ChunkBody {
                        max_regs,
                        code,
                        ..ChunkBody::default()
                    };
                    let res = VerifiedChunkBody::verify(body);
                    assert!(
                        res.is_err(),
                        "chunk without terminal Return or Ext(Throw) was accepted"
                    );
                    kani::cover!(mode == 0 && max_regs >= 1, "empty chunk rejected");
                    kani::cover!(
                        mode == 1 && op_byte == number::LoadSmi && max_regs >= 1,
                        "1-word non-Return final instruction rejected"
                    );
                    kani::cover!(
                        mode == 2 && ext_op == ExtOp::Nop as u8 && max_regs >= 1,
                        "2-word non-Throw Ext final instruction rejected"
                    );
                    core::mem::forget(res);
                }
            }

            fn stub_smallvec_push<A: smallvec::Array>(
                _jumps: &mut smallvec::SmallVec<A>,
                _value: A::Item,
            ) {
                kani::assert(false, "SmallVec::push reached without jump opcodes");
            }

            fn stub_smallvec_push_noop<A: smallvec::Array>(
                _jumps: &mut smallvec::SmallVec<A>,
                _value: A::Item,
            ) {
            }

            fn stub_verify_indexed(
                spans: &crate::compiler::bytecode::SpanTable,
                index: &[crate::compiler::bytecode::Checkpoint],
            ) -> Result<(), &'static str> {
                kani::assert(
                    spans.is_empty() && index.is_empty(),
                    "verify_indexed stub only handles empty spans",
                );
                Ok(())
            }

            fn stub_verify_const_arrays(_body: &ChunkBody) -> Result<(), super::JsError> {
                kani::assert(false, "verify_const_arrays reached with empty tables");
                Err(crate::parser::PError::stub())
            }

            fn stub_verify_class_defs(_body: &ChunkBody) -> Result<(), super::JsError> {
                kani::assert(false, "verify_class_defs reached with empty tables");
                Err(crate::parser::PError::stub())
            }

            fn stub_verify_switch(
                _body: &ChunkBody,
                _pc: usize,
                _slots: usize,
                _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
            ) -> Result<(), super::JsError> {
                kani::assert(false, "verify_switch reached without Switch opcode");
                Err(crate::parser::PError::stub())
            }

            fn stub_verify_switch_ok(
                _body: &ChunkBody,
                _pc: usize,
                _slots: usize,
                _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
            ) -> Result<(), super::JsError> {
                Ok(())
            }

            fn stub_is_strict_key(_constant: crate::value::Value) -> bool {
                kani::assert(false, "is_strict_key reached without Switch opcode");
                false
            }

            fn stub_compare_test_from_payload(
                _payload: u32,
            ) -> Option<crate::compiler::bytecode::CompareTest> {
                kani::assert(false, "CompareTest::from_payload reached unexpectedly");
                None
            }

            fn stub_sign_extend_24(_value: u32) -> i64 {
                kani::assert(false, "sign_extend_24 reached without jump opcodes");
                0
            }

            fn stub_verify_chunk_large(_body: &ChunkBody) -> Result<(), super::JsError> {
                kani::assert(false, "verify_chunk_large reached for short chunk");
                Err(crate::parser::PError::stub())
            }

            fn stub_verify_ext_unreachable(
                _body: &ChunkBody,
                _word: u32,
                _payload: u32,
                _pc: usize,
                _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
            ) -> Result<(), super::JsError> {
                kani::assert(false, "verify_ext reached unexpectedly");
                Err(crate::parser::PError::stub())
            }

            fn stub_verify_ext_ok(
                _body: &ChunkBody,
                _word: u32,
                _payload: u32,
                _pc: usize,
                _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
            ) -> Result<(), super::JsError> {
                Ok(())
            }

            fn stub_check_window_ok(
                _base: u8,
                _count: u16,
                _max_regs: u16,
            ) -> Result<(), super::JsError> {
                Ok(())
            }

            fn stub_reg_oob_error(_regs: &[u8], _max_regs: u16) -> super::JsError {
                crate::parser::PError::stub()
            }

            fn stub_window_oob_error(_base: u8, _count: u16) -> super::JsError {
                crate::parser::PError::stub()
            }

            fn stub_index_oob_error(_idx: u32, _what: &str) -> super::JsError {
                crate::parser::PError::stub()
            }

            fn stub_invalid(_message: impl Into<String>) -> super::JsError {
                crate::parser::PError::stub()
            }

            fn stub_jump_error(_pc: usize, _target: i64, _non_boundary: bool) -> super::JsError {
                crate::parser::PError::stub()
            }

            fn stub_handler_error(_index: usize, _suffix: &str) -> super::JsError {
                crate::parser::PError::stub()
            }

            fn no_digits(_out: &mut String, _n: u64) {}

            #[allow(dead_code)]
            fn main() {}
        }
    }

    mod strict_key;
    pub mod case_table {
        pub(crate) use super::strict_key::strict_key;
    }
}
