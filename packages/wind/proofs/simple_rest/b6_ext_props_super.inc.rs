// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn prove_ext_reg4_b0_b1_b2(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
    let r0 = usize::from(decode_bx(word) as u8);
    let b0 = usize::from(payload_b0(payload));
    let b1 = usize::from(payload_b1(payload));
    let r3 = usize::from(payload_b2(payload));
    let limit = usize::from(max_regs);
    assert!(r0 < limit, "Ext destination register out of bounds");
    assert!(b0 < limit, "Ext first operand register out of bounds");
    assert!(b1 < limit, "Ext second operand register out of bounds");
    assert!(r3 < limit, "Ext third operand register out of bounds");
    kani::cover!(
        r0 + 1 == limit && r3 + 1 == limit,
        "Ext accepts destination and third operand at the highest slot"
    );
}

verify_ext_proof!(
    prove_ext_get_super_elem,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_super_elem,
    {
        prove_ext_reg4_b0_b1_b2(ExtOp::GetSuperElem);
    }
);

verify_ext_proof!(
    prove_ext_set_super_elem,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_set_super_elem,
    {
        prove_ext_reg4_b0_b1_b2(ExtOp::SetSuperElem);
    }
);

// verify.rs conservatively checks the unused arg0 as u8 register for DefineComputedProp,
// so this proof verifies that check alongside the three used register operands.
verify_ext_proof!(
    prove_ext_define_computed_prop,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_define_computed_prop,
    {
        prove_ext_reg4_b0_b1_b2(ExtOp::DefineComputedProp);
    }
);

verify_ext_proof!(
    prove_ext_delete_elem,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_delete_elem,
    {
        prove_ext_reg3_b0_b1(ExtOp::DeleteElem);
    }
);

verify_ext_proof!(
    prove_ext_set_proto,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_set_proto,
    {
        prove_ext_reg3_b0_b1(ExtOp::SetProto);
    }
);

verify_ext_proof!(
    prove_ext_copy_data_props,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_copy_data_props,
    {
        let (word, payload, max_regs, body) = build_ext_body(ExtOp::CopyDataProps);
        let mut jumps = smallvec::SmallVec::new();
        kani::assume(super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok());
        let arg0 = decode_bx(word);
        let r0 = usize::from(arg0 as u8);
        let mode = (arg0 >> 8) as u8;
        let b0 = usize::from(payload_b0(payload));
        let b1 = usize::from(payload_b1(payload));
        let limit = usize::from(max_regs);
        assert!(
            r0 < limit,
            "CopyDataProps destination register out of bounds"
        );
        assert!(b0 < limit, "CopyDataProps source register out of bounds");
        assert!(b1 < limit, "CopyDataProps excluded register out of bounds");
        assert!(mode <= 5, "CopyDataProps mode out of range");
        assert!(
            mode == 0 || b1 == 0,
            "CopyDataProps nonzero mode requires zero excluded register"
        );
        kani::cover!(
            mode == 0 && b1 != 0 && b1 + 1 == limit,
            "CopyDataProps accepts nonzero excluded register in mode zero"
        );
        kani::cover!(
            mode == 5 && b1 == 0 && b0 + 1 == limit,
            "CopyDataProps accepts mode five with zero excluded register"
        );
    }
);
