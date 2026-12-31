// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_pow,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_pow,
    {
        prove_ext_reg3_b0_b1(ExtOp::Pow);
    }
);

verify_ext_proof!(
    prove_ext_eq,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_eq,
    {
        prove_ext_reg3_b0_b1(ExtOp::Eq);
    }
);

verify_ext_proof!(
    prove_ext_not_eq,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_not_eq,
    {
        prove_ext_reg3_b0_b1(ExtOp::NotEq);
    }
);

verify_ext_proof!(
    prove_ext_strict_not_eq,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_strict_not_eq,
    {
        prove_ext_reg3_b0_b1(ExtOp::StrictNotEq);
    }
);

verify_ext_proof!(
    prove_ext_gt,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_gt,
    {
        prove_ext_reg3_b0_b1(ExtOp::Gt);
    }
);

verify_ext_proof!(
    prove_ext_ge,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_ge,
    {
        prove_ext_reg3_b0_b1(ExtOp::Ge);
    }
);

verify_ext_proof!(
    prove_ext_in,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_in,
    {
        prove_ext_reg3_b0_b1(ExtOp::In);
    }
);

verify_ext_proof!(
    prove_ext_instance_of,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_instance_of,
    {
        prove_ext_reg3_b0_b1(ExtOp::InstanceOf);
    }
);

verify_ext_proof!(
    prove_ext_mul_mod,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_mul_mod,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::MulMod);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let r0 = usize::from(decode_bx(word) as u8);
        let b0 = usize::from(payload_b0(payload));
        let b1 = usize::from(payload_b1(payload));
        let b2 = usize::from(payload_b2(payload));
        let b3 = payload_b3(payload);
        let limit = usize::from(max_regs);
        assert!(r0 < limit, "MulMod destination register out of bounds");
        assert!(b0 < limit, "MulMod first operand register out of bounds");
        assert!(b1 < limit, "MulMod second operand register out of bounds");
        assert!(b2 < limit, "MulMod third operand register out of bounds");
        assert!(b3 <= 1, "MulMod flags out of range");
        kani::cover!(
            b3 == 0 && b2 + 1 == limit,
            "MulMod accepts zero flags with highest third operand"
        );
        kani::cover!(
            b3 == 1 && b2 + 1 == limit,
            "MulMod accepts one flag with highest third operand"
        );
    }
);

verify_ext_proof!(
    prove_ext_await,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_await,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::Await);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let r0 = usize::from(decode_bx(word) as u8);
        let b0 = usize::from(payload_b0(payload));
        let b1 = payload_b1(payload);
        let limit = usize::from(max_regs);
        assert!(r0 < limit, "Await destination register out of bounds");
        assert!(b0 < limit, "Await operand register out of bounds");
        assert!(
            usize::from(b1.saturating_sub(1)) < limit,
            "Await done register out of bounds"
        );
        assert!(
            b1 == 0 || usize::from(b1) <= limit,
            "Await done register exceeds max_regs"
        );
        // verify.rs leaves arg0 & YIELD_RETURN_PATH to the async-generator state machine,
        // so this proof checks only the register operands that the verifier validates.
        kani::cover!(
            b1 == 0 && r0 + 1 == limit,
            "Await accepts zero done register with highest destination"
        );
        kani::cover!(
            b1 != 0 && usize::from(b1) == limit && limit >= 2,
            "Await accepts nonzero done register equal to limit"
        );
    }
);
