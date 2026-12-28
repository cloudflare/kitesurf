// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

macro_rules! jump_proof {
    ($unwind:literal, $op_stub:ident, $ext_stub:ident, fn $name:ident() $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::$op_stub
        )]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            crate::compiler::verify::proof::$ext_stub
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
        #[kani::stub(
            super::jump_error,
            crate::compiler::verify::proof::stub_jump_error
        )]
        #[kani::stub(
            super::handler_error,
            crate::compiler::verify::proof::stub_handler_error
        )]
        #[kani::stub(
            String::with_capacity,
            crate::compiler::verify::proof::stub_string_with_capacity
        )]
        #[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
        #[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
        #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
        fn $name() $body
    };
}

macro_rules! strict_jump_proof {
    ($unwind:literal, $op_stub:ident, $ext_stub:ident, fn $name:ident() $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::$op_stub
        )]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            crate::compiler::verify::proof::$ext_stub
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
        #[kani::stub(
            super::jump_error,
            crate::compiler::verify::proof::stub_jump_error
        )]
        #[kani::stub(
            super::handler_error,
            crate::compiler::verify::proof::stub_handler_error
        )]
        #[kani::stub(
            String::with_capacity,
            crate::compiler::verify::proof::stub_string_with_capacity
        )]
        #[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
        #[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
        #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
        fn $name() $body
    };
}

macro_rules! switch_proof {
    ($unwind:literal, $op_stub:ident, $ext_stub:ident, fn $name:ident() $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::$op_stub
        )]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            crate::compiler::verify::proof::$ext_stub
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
        #[kani::stub(
            super::jump_error,
            crate::compiler::verify::proof::stub_jump_error
        )]
        #[kani::stub(
            super::handler_error,
            crate::compiler::verify::proof::stub_handler_error
        )]
        #[kani::stub(
            String::with_capacity,
            crate::compiler::verify::proof::stub_string_with_capacity
        )]
        #[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
        #[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
        #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
        fn $name() $body
    };
}

macro_rules! strict_switch_proof {
    ($unwind:literal, $op_stub:ident, $ext_stub:ident, fn $name:ident() $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::$op_stub
        )]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            crate::compiler::verify::proof::$ext_stub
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
        #[kani::stub(
            super::jump_error,
            crate::compiler::verify::proof::stub_jump_error
        )]
        #[kani::stub(
            super::handler_error,
            crate::compiler::verify::proof::stub_handler_error
        )]
        #[kani::stub(
            String::with_capacity,
            crate::compiler::verify::proof::stub_string_with_capacity
        )]
        #[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
        #[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
        #[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
        fn $name() $body
    };
}

jump_proof!(
    6,
    stub_opcode_jmp,
    stub_ext_nop,
    fn prove_uncond_jmp() {
        let delta: i32 = kani::any();
        let word = encode_sjx(Opcode::Jmp, delta);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        let target = 3 + i64::from(decode_sjx(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(target == 0, "Jmp accepts backward boundary target");
    }
);

jump_proof!(
    6,
    stub_opcode_jmp_if_false,
    stub_ext_nop,
    fn prove_cond_jmp_if_false() {
        let a: u8 = kani::any();
        let sbx: i16 = kani::any();
        let word = encode_abx(Opcode::JmpIfFalse, a, sbx as u16);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 3 + i64::from(decode_sbx(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "JmpIfFalse accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    6,
    stub_opcode_jmp_if_true,
    stub_ext_nop,
    fn prove_cond_jmp_if_true() {
        let a: u8 = kani::any();
        let sbx: i16 = kani::any();
        let word = encode_abx(Opcode::JmpIfTrue, a, sbx as u16);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 3 + i64::from(decode_sbx(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "JmpIfTrue accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    6,
    stub_opcode_lt_jmp_false,
    stub_ext_nop,
    fn prove_fused_lt_jmp_false() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let word = encode_abci(Opcode::LtJmpFalse, a, b, imm);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 3 + i64::from(decode_imm8(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 4 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "LtJmpFalse accepts forward boundary target at highest register"
        );
    }
);

jump_proof!(
    6,
    stub_opcode_le_jmp_false,
    stub_ext_nop,
    fn prove_fused_le_jmp_false() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let word = encode_abci(Opcode::LeJmpFalse, a, b, imm);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 3 + i64::from(decode_imm8(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 4 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "LeJmpFalse accepts forward boundary target at highest register"
        );
    }
);

jump_proof!(
    6,
    stub_opcode_eq_jmp_false,
    stub_ext_nop,
    fn prove_fused_eq_jmp_false() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let word = encode_abci(Opcode::EqJmpFalse, a, b, imm);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 3 + i64::from(decode_imm8(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 4 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "EqJmpFalse accepts forward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_lt_jmp_false_imm,
    stub_ext_nop,
    fn prove_imm_lt_jmp_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::LtJmpFalseImm, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "LtJmpFalseImm accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_le_jmp_false_imm,
    stub_ext_nop,
    fn prove_imm_le_jmp_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::LeJmpFalseImm, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "LeJmpFalseImm accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_eq_jmp_false_imm,
    stub_ext_nop,
    fn prove_imm_eq_jmp_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::EqJmpFalseImm, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "EqJmpFalseImm accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_add_int_imm_jmp,
    stub_ext_nop,
    fn prove_add_int_imm_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abci(Opcode::AddIntImmJmp, a, b, imm);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "AddIntImmJmp accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_update_numeric_jmp,
    stub_ext_nop,
    fn prove_update_numeric_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abci(Opcode::UpdateNumericJmp, a, b, imm);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "UpdateNumericJmp accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    8,
    stub_opcode_step_lt_jmp,
    stub_ext_nop,
    fn prove_step_lt_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abci(Opcode::StepLtJmp, a, b, imm);
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                ext_nop_word(),
                0,
                load_smi_word(),
                load_smi_word(),
                hdr,
                payload,
                ret_word(),
            ]),
            ..ChunkBody::default()
        };
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let delta = i64::from(decode_imm8(hdr));
        assert!(delta < 0);
        let body_target = 4 + delta;
        assert!(matches!(body_target, 0 | 2 | 3 | 4 | 6));
        assert!(matches!(body_target - 1, 0 | 2 | 3 | 4 | 6));
        assert!(4 + 2 == 6 && 6 < body.code.len());
        assert_eq!(decode::jump_target(&body.code, 4, hdr), Some(body_target));
        kani::cover!(
            delta == -1 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "StepLtJmp accepts valid body and slow targets"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_cmp_jmp,
    stub_ext_nop,
    fn prove_cmp_reg_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abc(Opcode::CmpJmp, a, b, c);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        assert!(CompareTest::from_payload(payload).is_some());
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            CompareTest::from_payload(payload) == Some(CompareTest::SameType) && target == 4,
            "CmpJmp accepts SameType and zero distance"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_cmp_imm_jmp,
    stub_ext_nop,
    fn prove_cmp_imm_jmp() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::CmpImmJmp, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(CompareTest::from_payload(payload).is_some_and(|t| t != CompareTest::SameType));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "CmpImmJmp accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_cmp_prim_jmp,
    stub_ext_nop,
    fn prove_cmp_prim_jmp() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::CmpPrimJmp, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(matches!(
            bx,
            0..=3 | PRIM_NULLISH | PRIM_STRICT_NULLISH | PRIM_TYPE..=PRIM_TYPE_LAST
        ));
        assert!(CompareTest::from_payload(payload).is_some_and(|t| t != CompareTest::SameType));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            bx == PRIM_TYPE_LAST && target == 4,
            "CmpPrimJmp accepts last primitive kind and zero distance"
        );
    }
);

strict_jump_proof!(
    7,
    stub_opcode_cmp_const_jmp,
    stub_ext_nop,
    fn prove_cmp_const_jmp() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let consts_len: u8 = kani::any();
        let consts = make_vec3(consts_len, || Value::from_bits(kani::any()));
        let hdr = encode_abx(Opcode::CmpConstJmp, a, bx);
        let mut body = build_2w_jump_body(hdr, payload, max_regs);
        body.consts = consts;
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(bx) < body.consts.len());
        let dist = payload & !JUMP_WHEN_TRUE;
        assert!(dist < (1 << 23));
        assert_eq!(
            strict_key(body.consts[usize::from(bx)]),
            Some(body.consts[usize::from(bx)])
        );
        assert_eq!(
            (4usize + dist as usize) as i64,
            4 + decode::sign_extend_24(payload)
        );
        assert!(matches!(4 + dist as usize, 4 | 5));
        assert_eq!(
            decode::jump_target(&body.code, 2, hdr),
            Some((4 + dist as usize) as i64)
        );
        kani::cover!(
            dist == 1 && usize::from(bx) + 1 == body.consts.len(),
            "CmpConstJmp accepts forward jump to Return using last const"
        );
    }
);

strict_switch_proof!(
    7,
    stub_opcode_switch_const,
    stub_ext_nop,
    fn prove_switch_const_table() {
        let a: u8 = kani::any();
        let bx: u16 = 1;
        let first: u32 = kani::any();
        kani::assume(first != TYPEOF_SWITCH_TABLE);
        let w2 = encode_sjx(Opcode::Jmp, kani::any());
        let w3 = encode_sjx(Opcode::Jmp, kani::any());
        let w4 = encode_sjx(Opcode::Jmp, kani::any());
        let max_regs: u16 = kani::any();
        let consts_len: u8 = kani::any();
        let consts = make_vec3(consts_len, || Value::from_bits(kani::any()));
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                encode_abx(Opcode::Switch, a, bx),
                first,
                w2,
                w3,
                w4,
                ret_word(),
            ]),
            consts,
            ..ChunkBody::default()
        };
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let slots = usize::from(bx) + 1;
        assert!(slots == 2 && slots.is_power_of_two());
        let last_const = first
            .checked_add(u32::from(bx))
            .expect("const index overflow");
        assert!((last_const as usize) < body.consts.len());
        for s in 0..2usize {
            let c = body.consts[(first as usize) + s];
            assert_eq!(strict_key(c), Some(c));
        }
        let slot: u32 = kani::any();
        kani::assume(slot <= 2);
        let jword = body.code[(2 + slot) as usize];
        assert_eq!(jword as u8, Opcode::Jmp as u8);
        let target = (3 + slot as i64) + i64::from(decode_sjx(jword));
        assert!((0..6).contains(&target) && target != 1);
        kani::cover!(
            first == 1 && body.consts.len() == 3 && slot == 2,
            "Switch const table accepts offset const slice and miss jump"
        );
    }
);

switch_proof!(
    13,
    stub_opcode_switch_typeof,
    stub_ext_nop,
    fn prove_switch_typeof_table() {
        let a: u8 = kani::any();
        let w2 = encode_sjx(Opcode::Jmp, kani::any());
        let w3 = encode_sjx(Opcode::Jmp, kani::any());
        let w4 = encode_sjx(Opcode::Jmp, kani::any());
        let w5 = encode_sjx(Opcode::Jmp, kani::any());
        let w6 = encode_sjx(Opcode::Jmp, kani::any());
        let w7 = encode_sjx(Opcode::Jmp, kani::any());
        let w8 = encode_sjx(Opcode::Jmp, kani::any());
        let w9 = encode_sjx(Opcode::Jmp, kani::any());
        let max_regs: u16 = kani::any();
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                encode_abx(Opcode::Switch, a, 7),
                TYPEOF_SWITCH_TABLE,
                w2,
                w3,
                w4,
                w5,
                w6,
                w7,
                w8,
                w9,
                ret_word(),
            ]),
            ..ChunkBody::default()
        };
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let slot: u32 = kani::any();
        kani::assume(slot < 8);
        let jword = body.code[(2 + slot) as usize];
        assert_eq!(jword as u8, Opcode::Jmp as u8);
        let target = (3 + slot as i64) + i64::from(decode_sjx(jword));
        assert!((0..11).contains(&target) && target != 1);
        kani::cover!(
            slot == 7 && usize::from(a) + 1 == usize::from(max_regs),
            "Switch typeof table accepts slot 7 and highest register"
        );
    }
);

#[kani::proof]
#[kani::unwind(6)]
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
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_switch_direct_rejects() {
    let bx: u16 = kani::any();
    let first: u32 = kani::any();
    let w2: u32 = kani::any();
    let w3: u32 = kani::any();
    let w4: u32 = kani::any();
    let consts_len: u8 = kani::any();
    let consts = make_vec3(consts_len, || Value::ZERO);
    let body = ChunkBody {
        max_regs: 1,
        code: Box::new([encode_abx(Opcode::Switch, 0, bx), first, w2, w3, w4]),
        consts,
        ..ChunkBody::default()
    };
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(
        super::const_arrays::verify_switch(&body, 0, usize::from(bx) + 1, &mut jumps).is_ok(),
    );
    assert!(first != TYPEOF_SWITCH_TABLE);
    let slots = usize::from(bx) + 1;
    assert!(slots.is_power_of_two() && (slots == 1 || slots == 2));
    let table_end = 2 + slots + 1;
    assert!(table_end <= body.code.len());
    for i in 2..table_end {
        assert_eq!(decode_op(body.code[i]), Opcode::Jmp);
    }
    assert!((first as usize) + slots <= body.consts.len());
    kani::cover!(
        slots == 2,
        "verify_switch directly accepts 2-slot const table with real Opcode::from_u8"
    );
}

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_jmp_if_nullish,
    fn prove_ext_jmp_if_nullish() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::JmpIfNullish as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(arg0 as u8) + 1 == usize::from(max_regs),
            "JmpIfNullish accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_jmp_if_not_nullish,
    fn prove_ext_jmp_if_not_nullish() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::JmpIfNotNullish as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(arg0 as u8) + 1 == usize::from(max_regs),
            "JmpIfNotNullish accepts backward boundary target at highest register"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_find_scope,
    fn prove_ext_find_scope() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let atoms_len: u8 = kani::any();
        let atoms = make_vec4(atoms_len, || Atom(kani::any()));
        let hdr = encode_abx(Opcode::Ext, ExtOp::FindScope as u8, arg0);
        let mut body = build_2w_jump_body(hdr, payload, max_regs);
        body.cold = Some(Box::new(ChunkCold {
            atoms,
            ..ChunkCold::default()
        }));
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        let source = (arg0 >> 8) as u8;
        if source != SCOPE_FROM_CLOSURE {
            assert!(usize::from(source) < usize::from(max_regs));
        }
        assert!(((payload & 0xFFFF) as usize) < body.atoms().len());
        let skip = (payload >> 24) as usize;
        let target = 4 + skip;
        assert!(matches!(target, 4 | 5));
        assert_eq!(
            decode::jump_target(&body.code, 2, hdr),
            (skip != 0).then_some(target as i64)
        );
        kani::cover!(
            skip == 1 && source == SCOPE_FROM_CLOSURE,
            "FindScope accepts nonzero skip with closure source"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_yield,
    stub_ext_yield,
    fn prove_ext_yield_plain() {
        let arg0: u16 = kani::any();
        kani::assume(arg0 & YIELD_RETURN_PATH != 0);
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::Yield as u8, arg0);
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                ext_nop_word(),
                0,
                hdr,
                payload,
                encode_sjx(Opcode::Jmp, kani::any()),
                ret_word(),
            ]),
            ..ChunkBody::default()
        };
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from((payload & 0xFF) as u8) < usize::from(max_regs));
        assert!(2 + 3 < body.code.len());
        assert_eq!(body.code[4] as u8, Opcode::Jmp as u8);
        let target = 5 + i64::from(decode_sjx(body.code[4]));
        assert_2w_jump_boundary(target);
        kani::cover!(
            usize::from(arg0 as u8) + 1 == usize::from(max_regs) && target == 0,
            "Yield accepts return path jump"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_yield,
    stub_ext_yield_star,
    fn prove_ext_yield_star() {
        let arg0: u16 = kani::any();
        kani::assume(arg0 & YIELD_RETURN_PATH != 0);
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::YieldStar as u8, arg0);
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                ext_nop_word(),
                0,
                hdr,
                payload,
                encode_sjx(Opcode::Jmp, kani::any()),
                ret_word(),
            ]),
            ..ChunkBody::default()
        };
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from((payload & 0xFF) as u8) < usize::from(max_regs));
        assert!(2 + 3 < body.code.len());
        assert_eq!(body.code[4] as u8, Opcode::Jmp as u8);
        let target = 5 + i64::from(decode_sjx(body.code[4]));
        assert_2w_jump_boundary(target);
        kani::cover!(
            usize::from(arg0 as u8) + 1 == usize::from(max_regs) && target == 0,
            "YieldStar accepts return path jump"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_for_in_next,
    fn prove_ext_for_in_next() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::ForInNext as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 3 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 4 == usize::from(max_regs) && target == 0,
            "ForInNext accepts highest register window and backward target"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_iter_open,
    fn prove_ext_iter_open() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::IterOpen as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "IterOpen accepts highest register window and forward target"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_iter_skip_close,
    fn prove_ext_iter_skip_close() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::IterSkipClose as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "IterSkipClose accepts highest register window and forward target"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_iter_step_pair,
    fn prove_ext_iter_step_pair() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::IterStepPair as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) + 1 < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 as u8) + 2 == usize::from(max_regs) && target == 0,
            "IterStepPair accepts highest register window and backward target"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_async_iter_open,
    fn prove_ext_async_iter_open() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::AsyncIterOpen as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "AsyncIterOpen accepts highest register window and forward target"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_async_iter_step,
    fn prove_ext_async_iter_step() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::AsyncIterStep as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "AsyncIterStep accepts highest register window and forward target"
        );
    }
);

jump_proof!(
    7,
    stub_opcode_ext_slow,
    stub_ext_unpack_array,
    fn prove_ext_unpack_array() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = encode_abx(Opcode::Ext, ExtOp::UnpackArray as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        let count = (payload >> 24) as u8;
        assert!(count != 0);
        let end = usize::from((arg0 >> 8) as u8) + usize::from(count);
        assert!(end <= usize::from(max_regs).min(256));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            count >= 2 && end == usize::from(max_regs) && target == 5,
            "UnpackArray accepts multi-register window and forward target"
        );
    }
);
