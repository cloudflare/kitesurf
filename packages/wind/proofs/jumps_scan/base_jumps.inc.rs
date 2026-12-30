// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fast_jump_proof!(
    5,
    stub_opcode_jmp,
    fn prove_uncond_jmp() {
        let word = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        let target = 3 + i64::from(decode_sjx(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(target == 0, "Jmp accepts backward boundary target");
        core::mem::forget(body);
    }
);

fast_jump_proof!(
    5,
    stub_opcode_jmp_if_false,
    fn prove_cond_jmp_if_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let word = word_abx(Opcode::JmpIfFalse, a, bx);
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
        core::mem::forget(body);
    }
);

fast_jump_proof!(
    5,
    stub_opcode_jmp_if_true,
    fn prove_cond_jmp_if_true() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let word = word_abx(Opcode::JmpIfTrue, a, bx);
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
        core::mem::forget(body);
    }
);

fast_jump_proof!(
    5,
    stub_opcode_lt_jmp_false,
    fn prove_fused_lt_jmp_false() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let word = word_abci(Opcode::LtJmpFalse, a, b, imm);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 3 + i64::from(decode_imm8(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 3 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "LtJmpFalse accepts forward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

fast_jump_proof!(
    5,
    stub_opcode_le_jmp_false,
    fn prove_fused_le_jmp_false() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let word = word_abci(Opcode::LeJmpFalse, a, b, imm);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 3 + i64::from(decode_imm8(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 3 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "LeJmpFalse accepts forward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

fast_jump_proof!(
    5,
    stub_opcode_eq_jmp_false,
    fn prove_fused_eq_jmp_false() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let word = word_abci(Opcode::EqJmpFalse, a, b, imm);
        let max_regs: u16 = kani::any();
        let body = build_1w_jump_body(word, max_regs);
        kani::assume(super::verify_chunk(&body).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 3 + i64::from(decode_imm8(word));
        assert_1w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, word), Some(target));
        kani::cover!(
            target == 3 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "EqJmpFalse accepts forward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_lt_jmp_false_imm,
    stub_ext_nop,
    fn prove_imm_lt_jmp_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::LtJmpFalseImm, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "LtJmpFalseImm accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_le_jmp_false_imm,
    stub_ext_nop,
    fn prove_imm_le_jmp_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::LeJmpFalseImm, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "LeJmpFalseImm accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_eq_jmp_false_imm,
    stub_ext_nop,
    fn prove_imm_eq_jmp_false() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::EqJmpFalseImm, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "EqJmpFalseImm accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_add_int_imm_jmp,
    stub_ext_nop,
    fn prove_add_int_imm_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abci(Opcode::AddIntImmJmp, a, b, imm);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "AddIntImmJmp accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_update_numeric_jmp,
    stub_ext_nop,
    fn prove_update_numeric_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abci(Opcode::UpdateNumericJmp, a, b, imm);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "UpdateNumericJmp accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_instance_of_jmp,
    stub_ext_nop,
    fn prove_instance_of_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abc(Opcode::InstanceOfJmp, a, b, c);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(usize::from(b) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a.max(b)) + 1 == usize::from(max_regs),
            "InstanceOfJmp accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    8,
    const_opcode_step_lt_jmp,
    stub_ext_nop,
    fn prove_step_lt_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let imm: i8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abci(Opcode::StepLtJmp, a, b, imm);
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
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            4,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(6));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 5).is_ok());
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
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_cmp_jmp,
    stub_ext_nop,
    fn prove_cmp_reg_jmp() {
        let a: u8 = kani::any();
        let b: u8 = kani::any();
        let c: u8 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abc(Opcode::CmpJmp, a, b, c);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_cmp_imm_jmp,
    stub_ext_nop,
    fn prove_cmp_imm_jmp() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::CmpImmJmp, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        assert!(CompareTest::from_payload(payload).is_some_and(|t| t != CompareTest::SameType));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(a) + 1 == usize::from(max_regs),
            "CmpImmJmp accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_cmp_prim_jmp,
    stub_ext_nop,
    fn prove_cmp_prim_jmp() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::CmpPrimJmp, a, bx);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);

strict_jump_proof!(
    7,
    const_opcode_cmp_const_jmp,
    stub_ext_nop,
    fn prove_cmp_const_jmp() {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let consts_len: u8 = kani::any();
        let consts = make_vec3(consts_len, || Value::from_bits(kani::any()));
        let hdr = word_abx(Opcode::CmpConstJmp, a, bx);
        let mut body = build_2w_jump_body(hdr, payload, max_regs);
        body.consts = consts;
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            2,
            hdr,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(4));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);

switch_const_proof!(
    6,
    fn prove_switch_const_table() {
        let a: u8 = kani::any();
        let bx: u16 = 1;
        let first: u32 = kani::any();
        kani::assume(first != TYPEOF_SWITCH_TABLE);
        let w2 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w3 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w4 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let max_regs: u16 = kani::any();
        let consts_len: u8 = kani::any();
        let consts = make_vec3(consts_len, || Value::from_bits(kani::any()));
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                word_abx(Opcode::Switch, a, bx),
                first,
                w2,
                w3,
                w4,
                ret_word(),
            ]),
            consts,
            ..ChunkBody::default()
        };
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            0,
            body.code[0],
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(2));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1).is_ok());
        assert!(usize::from(a) < usize::from(max_regs));
        let slots = usize::from(bx) + 1;
        assert!(slots == 2 && slots.is_power_of_two());
        let last_const = first
            .checked_add(u32::from(bx))
            .expect("const index overflow");
        assert!((last_const as usize) < body.consts.len());
        for s in 0..2usize {
            let c = body.consts[(first as usize) + s];
            assert!(
                stub_switch_is_strict_key(c),
                "switch case constant bypassed is_strict_key"
            );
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
        core::mem::forget(body);
    }
);

#[kani::proof]
fn prove_switch_is_strict_key() {
    let v = Value::from_bits(kani::any());
    let accepted = super::const_arrays::is_strict_key(v);
    if !v.is_f64() {
        assert!(accepted, "non-f64 values are always strict keys");
    } else {
        let n = v.as_f64_unchecked();
        assert!(!accepted || !n.is_nan(), "NaN must never be a strict key");
        assert!(
            !accepted || n.to_bits() != (-0.0f64).to_bits(),
            "-0.0 must never be a strict key"
        );
        assert!(
            !accepted || n.to_bits() != (0.0f64).to_bits(),
            "+0.0 f64 must never be a strict key"
        );
    }
    kani::cover!(accepted && v.is_f64(), "non-i32 f64 accepted as strict key");
    kani::cover!(!accepted, "non-canonical f64 rejected as strict key");
}

switch_typeof_proof!(
    12,
    fn prove_switch_typeof_table() {
        let a: u8 = kani::any();
        let w2 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w3 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w4 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w5 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w6 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w7 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w8 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let w9 = word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any());
        let max_regs: u16 = kani::any();
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                word_abx(Opcode::Switch, a, 7),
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
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let next_pc = super::verify_instruction_slow(
            &body,
            0,
            body.code[0],
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(next_pc.is_ok());
        assert_eq!(next_pc.ok(), Some(2));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1).is_ok());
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
        core::mem::forget(body);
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
#[kani::stub(
    super::const_arrays::switch_table_error,
    crate::compiler::verify::proof::stub_switch_table_error
)]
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
        code: Box::new([word_abx(Opcode::Switch, 0, bx), first, w2, w3, w4]),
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
    core::mem::forget(body);
}
