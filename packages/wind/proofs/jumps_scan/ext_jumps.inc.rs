// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_jmp_if_nullish,
    fn prove_ext_jmp_if_nullish() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::JmpIfNullish as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(arg0 as u8) + 1 == usize::from(max_regs),
            "JmpIfNullish accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_jmp_if_not_nullish,
    fn prove_ext_jmp_if_not_nullish() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::JmpIfNotNullish as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            target == 0 && usize::from(arg0 as u8) + 1 == usize::from(max_regs),
            "JmpIfNotNullish accepts backward boundary target at highest register"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_find_scope,
    fn prove_ext_find_scope() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let atoms_len: u8 = kani::any();
        let atoms = make_vec4(atoms_len, || Atom(kani::any()));
        let hdr = word_abx(Opcode::Ext, ExtOp::FindScope as u8, arg0);
        let mut body = build_2w_jump_body(hdr, payload, max_regs);
        body.cold = Some(Box::new(ChunkCold {
            atoms,
            ..ChunkCold::default()
        }));
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_jmp,
    const_ext_yield,
    fn prove_ext_yield_plain() {
        let arg0: u16 = kani::any();
        kani::assume(arg0 & YIELD_RETURN_PATH != 0);
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::Yield as u8, arg0);
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                ext_nop_word(),
                0,
                hdr,
                payload,
                word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any()),
                ret_word(),
            ]),
            ..ChunkBody::default()
        };
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        let target = 5 + i64::from(decode_sjx(body.code[4]));
        jumps.push((4, target));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_jmp,
    const_ext_yield_star,
    fn prove_ext_yield_star() {
        let arg0: u16 = kani::any();
        kani::assume(arg0 & YIELD_RETURN_PATH != 0);
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::YieldStar as u8, arg0);
        let body = ChunkBody {
            max_regs,
            code: Box::new([
                ext_nop_word(),
                0,
                hdr,
                payload,
                word_sjx(Opcode::Jmp, kani::any(), kani::any(), kani::any()),
                ret_word(),
            ]),
            ..ChunkBody::default()
        };
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        let target = 5 + i64::from(decode_sjx(body.code[4]));
        jumps.push((4, target));
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_for_in_next,
    fn prove_ext_for_in_next() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::ForInNext as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 3 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 4 == usize::from(max_regs) && target == 0,
            "ForInNext accepts highest register window and backward target"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_iter_open,
    fn prove_ext_iter_open() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::IterOpen as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "IterOpen accepts highest register window and forward target"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_iter_skip_close,
    fn prove_ext_iter_skip_close() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::IterSkipClose as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "IterSkipClose accepts highest register window and forward target"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_iter_step_pair,
    fn prove_ext_iter_step_pair() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::IterStepPair as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) + 1 < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 as u8) + 2 == usize::from(max_regs) && target == 0,
            "IterStepPair accepts highest register window and backward target"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_async_iter_open,
    fn prove_ext_async_iter_open() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::AsyncIterOpen as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "AsyncIterOpen accepts highest register window and forward target"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_async_iter_step,
    fn prove_ext_async_iter_step() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::AsyncIterStep as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
        assert!(usize::from(arg0 as u8) < usize::from(max_regs));
        assert!(usize::from(arg0 >> 8) + 2 < usize::from(max_regs));
        let target = 4 + decode::sign_extend_24(payload);
        assert_2w_jump_boundary(target);
        assert_eq!(decode::jump_target(&body.code, 2, hdr), Some(target));
        kani::cover!(
            usize::from(arg0 >> 8) + 3 == usize::from(max_regs) && target == 4,
            "AsyncIterStep accepts highest register window and forward target"
        );
        core::mem::forget(body);
    }
);

jump_proof!(
    7,
    const_opcode_ext,
    const_ext_unpack_array,
    fn prove_ext_unpack_array() {
        let arg0: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let hdr = word_abx(Opcode::Ext, ExtOp::UnpackArray as u8, arg0);
        let body = build_2w_jump_body(hdr, payload, max_regs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, hdr, payload, 2, &mut jumps).is_ok());
        kani::assume(super::verify_tail(&body, &jumps, |pc| pc != 1 && pc != 3).is_ok());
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
        core::mem::forget(body);
    }
);
