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
        // verify.rs does not check b1 when payload & (1 << 31) != 0 selects the arguments object;
        // VM dispatch uses bounds-checked read_reg, so the proof records this accepted quirk.
        kani::cover!(
            (payload & (1 << 31)) != 0 && usize::from(payload_b1(payload)) >= usize::from(max_regs),
            "RestParams accepts unchecked b1 when high bit is set"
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
        let reg = usize::from(decode_bx(word) as u8);
        let limit = usize::from(max_regs);
        assert!(reg < limit, "CloseUpvals register out of bounds");
        assert!(
            payload == 0 || (u32::from(WIDE_SLOT_BASE)..=u32::from(u16::MAX)).contains(&payload),
            "CloseUpvals wide start out of range"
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
