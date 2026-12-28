// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_bit_not,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_bit_not,
    {
        prove_ext_reg2_b0(ExtOp::BitNot);
    }
);

verify_ext_proof!(
    prove_ext_pos,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_pos,
    {
        prove_ext_reg2_b0(ExtOp::Pos);
    }
);

verify_ext_proof!(
    prove_ext_type_of,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_type_of,
    {
        prove_ext_reg2_b0(ExtOp::TypeOf);
    }
);

verify_ext_proof!(
    prove_ext_to_object,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_to_object,
    {
        prove_ext_reg2_b0(ExtOp::ToObject);
    }
);

verify_ext_proof!(
    prove_ext_to_property_key,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_to_property_key,
    {
        prove_ext_reg2_b0(ExtOp::ToPropertyKey);
    }
);

verify_ext_proof!(
    prove_ext_to_add_prim,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_to_add_prim,
    {
        prove_ext_reg2_b0(ExtOp::ToAddPrim);
    }
);

verify_ext_proof!(
    prove_ext_set_home_object,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_set_home_object,
    {
        prove_ext_reg2_b0(ExtOp::SetHomeObject);
    }
);

verify_ext_proof!(
    prove_ext_append_local,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_append_local,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::AppendLocal);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let r1 = usize::from(payload_b0(payload));
        let limit = usize::from(max_regs);
        assert!(arg0 < 256, "AppendLocal destination register out of range");
        assert!(payload < 256, "AppendLocal payload out of range");
        assert!(r0 < limit, "AppendLocal destination register out of bounds");
        assert!(r1 < limit, "AppendLocal operand register out of bounds");
        kani::cover!(
            r0 + 1 == limit && r1 + 1 == limit,
            "AppendLocal accepts both registers at the highest slot"
        );
    }
);

verify_ext_proof!(
    prove_ext_new_regexp_regs,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_new_regexp_regs,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::NewRegExpRegs);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let r1 = usize::from((arg0 >> 8) as u8);
        let limit = usize::from(max_regs);
        assert!(
            r0 < limit,
            "NewRegExpRegs destination register out of bounds"
        );
        assert!(r1 < limit, "NewRegExpRegs source register out of bounds");
        kani::cover!(
            r0 + 1 == limit && r1 + 1 == limit,
            "NewRegExpRegs accepts both registers at the highest slot"
        );
    }
);

verify_ext_proof!(
    prove_ext_get_arguments_length,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_arguments_length,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::GetArgumentsLength);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let hi = (arg0 >> 8) as u8;
        let limit = usize::from(max_regs);
        assert!(
            r0 < limit,
            "GetArgumentsLength destination register out of bounds"
        );
        assert!(
            hi == 0 || usize::from(hi) < limit,
            "GetArgumentsLength high register out of bounds"
        );
        kani::cover!(
            hi == 0 && r0 + 1 == limit,
            "GetArgumentsLength accepts zero high byte with highest register"
        );
        kani::cover!(
            hi != 0 && usize::from(hi) + 1 == limit,
            "GetArgumentsLength accepts nonzero high byte at highest slot"
        );
    }
);
