// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_push_scope,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_push_scope,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::PushScope);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let r0 = usize::from(decode_bx(word) as u8);
        let b0 = payload_b0(payload);
        let b1 = payload_b1(payload);
        let limit = usize::from(max_regs);
        assert!(r0 < limit, "PushScope destination register out of bounds");
        assert!(
            b0 == 0xFF || usize::from(b0) < limit,
            "PushScope scope register out of bounds"
        );
        assert!(
            b1 == SCOPE_FROM_CLOSURE || usize::from(b1) < limit,
            "PushScope closure source register out of bounds"
        );
        kani::cover!(
            b0 == 0xFF && b1 == SCOPE_FROM_CLOSURE && limit == 1,
            "PushScope accepts both sentinel operands with one register"
        );
        kani::cover!(
            b0 != 0xFF
                && b1 != SCOPE_FROM_CLOSURE
                && usize::from(b0) + 1 == limit
                && usize::from(b1) + 1 == limit,
            "PushScope accepts both operands at the highest slot"
        );
    }
);

verify_ext_proof!(
    prove_ext_variable_scope,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_variable_scope,
    {
        let (word, payload, max_regs, body) = build_ext_body_with_atoms(ExtOp::VariableScope);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let source = (arg0 >> 8) as u8;
        let limit = usize::from(max_regs);
        let atom_idx = (payload & 0xFFFF) as usize;
        assert!(
            r0 < limit,
            "VariableScope destination register out of bounds"
        );
        assert!(
            source == SCOPE_FROM_CLOSURE || usize::from(source) < limit,
            "VariableScope source register out of bounds"
        );
        assert!(
            atom_idx < body.atoms().len(),
            "VariableScope atom index out of bounds"
        );
        assert!(jumps.is_empty(), "VariableScope must not record jumps");
        kani::cover!(
            source == SCOPE_FROM_CLOSURE && limit == 1 && atom_idx + 1 == body.atoms().len(),
            "VariableScope accepts closure scope source with last atom"
        );
        kani::cover!(
            source != SCOPE_FROM_CLOSURE
                && usize::from(source) + 1 == limit
                && atom_idx + 1 == body.atoms().len(),
            "VariableScope accepts highest source register with last atom"
        );
    }
);

verify_ext_proof!(
    prove_ext_scope_get,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_scope_get,
    {
        prove_ext_scope_atom(ExtOp::ScopeGet);
    }
);

verify_ext_proof!(
    prove_ext_scope_set,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_scope_set,
    {
        prove_ext_scope_atom(ExtOp::ScopeSet);
    }
);

verify_ext_proof!(
    prove_ext_scope_delete,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_scope_delete,
    {
        prove_ext_scope_atom(ExtOp::ScopeDelete);
    }
);
