// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_create_private_key,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_create_private_key,
    {
        prove_ext_reg1(ExtOp::CreatePrivateKey);
    }
);

verify_ext_proof!(
    prove_ext_get_new_target,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_new_target,
    {
        prove_ext_reg1(ExtOp::GetNewTarget);
    }
);

verify_ext_proof!(
    prove_ext_get_import_meta,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_import_meta,
    {
        prove_ext_reg1(ExtOp::GetImportMeta);
    }
);

verify_ext_proof!(
    prove_ext_create_arguments,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_create_arguments,
    {
        prove_ext_reg1(ExtOp::CreateArguments);
    }
);

verify_ext_proof!(
    prove_ext_get_super_base,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_super_base,
    {
        prove_ext_reg1(ExtOp::GetSuperBase);
    }
);

verify_ext_proof!(
    prove_ext_rest_params,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_rest_params,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::RestParams);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        check_ext_reg1(word, max_regs);
        let b1 = usize::from(payload_b1(payload));
        let limit = usize::from(max_regs);
        assert!(
            (payload & (1 << 31)) == 0 || b1 < limit,
            "RestParams b1 register out of bounds when high bit is set"
        );
        kani::cover!(
            (payload & (1 << 31)) != 0 && b1 + 1 == limit,
            "RestParams accepts highest b1 register when high bit is set"
        );
    }
);

verify_ext_proof!(
    prove_ext_close_upvals,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_close_upvals,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::CloseUpvals);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let reg = usize::from(arg0);
        let limit = usize::from(max_regs);
        let wide = (u32::from(WIDE_SLOT_BASE)..=u32::from(u16::MAX)).contains(&payload);
        if arg0 == u16::from(NO_FAST_REG) {
            assert!(
                wide,
                "CloseUpvals without a fast register needs a wide start"
            );
        } else {
            assert!(
                arg0 < u16::from(NO_FAST_REG),
                "CloseUpvals register out of range"
            );
            assert!(reg < limit, "CloseUpvals register out of bounds");
            assert!(payload == 0 || wide, "CloseUpvals wide start out of range");
        }
        kani::cover!(
            arg0 == u16::from(NO_FAST_REG) && payload == u32::from(WIDE_SLOT_BASE) && limit == 1,
            "CloseUpvals accepts no fast register with a wide start"
        );
        kani::cover!(
            payload == 0 && reg + 1 == limit,
            "CloseUpvals accepts zero payload with highest register"
        );
        kani::cover!(
            payload == u32::from(WIDE_SLOT_BASE) && reg + 1 == limit,
            "CloseUpvals accepts WIDE_SLOT_BASE with highest register"
        );
        kani::cover!(
            payload == u32::from(u16::MAX),
            "CloseUpvals accepts the maximum wide slot"
        );
    }
);
