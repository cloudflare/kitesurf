// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_get_private_key,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_private_key,
    {
        prove_ext_reg3_b0_b1(ExtOp::GetPrivateKey);
    }
);

fn prove_ext_private_key_regs(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
    let b0 = usize::from(payload_b0(payload));
    let b1 = usize::from(payload_b1(payload));
    let b2 = usize::from(payload_b2(payload));
    let limit = usize::from(max_regs);
    assert!(b0 < limit, "private key first register out of bounds");
    assert!(b1 < limit, "private key second register out of bounds");
    assert!(b2 < limit, "private key third register out of bounds");
    kani::cover!(
        b0 + 1 == limit && b2 + 1 == limit,
        "private key op accepts first and third registers at the highest slot"
    );
}

verify_ext_proof!(
    prove_ext_set_private_key,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_set_private_key,
    {
        prove_ext_private_key_regs(ExtOp::SetPrivateKey);
    }
);

verify_ext_proof!(
    prove_ext_define_private_key,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_define_private_key,
    {
        prove_ext_private_key_regs(ExtOp::DefinePrivateKey);
    }
);

verify_ext_proof!(
    prove_ext_has_private_key,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_has_private_key,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::HasPrivateKey);
        let ic_len: u8 = kani::any();
        kani::assume(ic_len <= 4);
        let use_warm: bool = kani::any();
        let mut body = body;
        if use_warm {
            body.ics = symbolic_ics(ic_len);
        } else {
            body.ic_atoms = symbolic_ic_atoms(ic_len);
        }
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let b0 = usize::from(payload_b0(payload));
        let b1 = payload_b1(payload);
        let limit = usize::from(max_regs);
        assert!(
            r0 < limit,
            "HasPrivateKey destination register out of bounds"
        );
        assert!(b0 < limit, "HasPrivateKey operand register out of bounds");
        if payload_b3(payload) == HAS_THROUGH_CACHE {
            assert!(
                usize::from(b1) < body.ic_count(),
                "HasPrivateKey cache index out of bounds"
            );
        } else {
            assert!(
                usize::from(b1) < limit,
                "HasPrivateKey key register out of bounds"
            );
        }
        kani::cover!(
            payload_b3(payload) == HAS_THROUGH_CACHE && usize::from(b1) + 1 == body.ic_count(),
            "HasPrivateKey accepts the last cache entry through cache mode"
        );
        kani::cover!(
            payload_b3(payload) != HAS_THROUGH_CACHE && usize::from(b1) + 1 == limit,
            "HasPrivateKey accepts the highest key register in register mode"
        );
    }
);
