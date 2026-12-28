// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_get_wide_local,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_get_wide_local,
    {
        prove_ext_wide_local(ExtOp::GetWideLocal);
    }
);

verify_ext_proof!(
    prove_set_wide_local,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_set_wide_local,
    {
        prove_ext_wide_local(ExtOp::SetWideLocal);
    }
);

verify_ext_proof!(
    prove_ext_load_const_wide,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_load_const_wide,
    {
        let (word, payload, max_regs, body) = build_ext_body_with_consts(ExtOp::LoadConstWide);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let limit = usize::from(max_regs);
        assert!(
            arg0 < 256,
            "LoadConstWide destination register out of range"
        );
        assert!(
            r0 < limit,
            "LoadConstWide destination register out of bounds"
        );
        assert!(
            (payload as usize) < body.consts.len(),
            "LoadConstWide constant index out of bounds"
        );
        kani::cover!(
            r0 + 1 == limit && (payload as usize) + 1 == body.consts.len(),
            "LoadConstWide accepts highest register and last constant"
        );
    }
);

verify_ext_proof!(
    prove_ext_get_template,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_template,
    {
        let (word, payload, max_regs, body) = build_ext_body_with_consts(ExtOp::GetTemplate);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from((arg0 & 0xFF) as u8);
        let first = ((payload & 0xFFFF) | (u32::from(arg0 >> 8) << 16)) as usize;
        let count = (payload >> 16) as usize;
        let limit = usize::from(max_regs);
        assert!(r0 < limit, "GetTemplate destination register out of bounds");
        assert!(
            first < body.consts.len(),
            "GetTemplate first constant out of bounds"
        );
        assert!(
            first + 2 * count < body.consts.len(),
            "GetTemplate template range out of bounds"
        );
        kani::cover!(
            count == 0 && first + 1 == body.consts.len(),
            "GetTemplate accepts a single template constant"
        );
        kani::cover!(
            count == 2 && first + 2 * count + 1 == body.consts.len(),
            "GetTemplate accepts a two-expression template range"
        );
    }
);

// verify.rs checks heritage != 0xFFFF on 16 bits and validates heritage as u8, matching VM
// dispatch while leaving heritage bits 24..31 unchecked by the verifier.
verify_ext_proof!(
    prove_ext_create_class,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_create_class,
    {
        let (word, payload, max_regs, body) = build_ext_body_with_children(ExtOp::CreateClass);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let child_idx = (payload & 0xFFFF) as usize;
        let heritage = payload >> 16;
        let limit = usize::from(max_regs);
        assert!(r0 < limit, "CreateClass destination register out of bounds");
        assert!(
            child_idx < body.child_chunks().len(),
            "CreateClass child chunk out of bounds"
        );
        assert!(
            heritage == 0xFFFF || usize::from(heritage as u8) < limit,
            "CreateClass heritage register out of bounds"
        );
        kani::cover!(
            heritage == 0xFFFF && limit == 1 && child_idx + 1 == body.child_chunks().len(),
            "CreateClass accepts sentinel heritage with last child chunk"
        );
        kani::cover!(
            heritage != 0xFFFF && usize::from(heritage as u8) + 1 == limit,
            "CreateClass accepts highest heritage register"
        );
    }
);

verify_ext_proof!(
    prove_ext_get_argument,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_argument,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::GetArgument);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let r1 = usize::from((arg0 >> 8) as u8);
        let b0 = usize::from(payload_b0(payload));
        let limit = usize::from(max_regs);
        assert!(r0 < limit, "GetArgument destination register out of bounds");
        assert!(r1 < limit, "GetArgument arguments register out of bounds");
        assert!(
            payload & ARG_INDEX_IMM != 0 || b0 < limit,
            "GetArgument index register out of bounds"
        );
        kani::cover!(
            payload & ARG_INDEX_IMM != 0 && b0 >= limit,
            "GetArgument accepts unchecked b0 when ARG_INDEX_IMM is set"
        );
        kani::cover!(
            payload & ARG_INDEX_IMM == 0 && b0 + 1 == limit,
            "GetArgument accepts highest index register without immediate flag"
        );
    }
);
