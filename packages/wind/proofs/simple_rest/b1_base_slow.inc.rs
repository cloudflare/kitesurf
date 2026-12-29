// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn prove_base_reg3(op: Opcode) {
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let word = encode_abc(op, a, b, c);
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, payload, ret_undef()]),
        ..ChunkBody::default()
    };
    let truncated = ChunkBody {
        max_regs,
        code: Box::new([word]),
        ..ChunkBody::default()
    };
    let mut jumps = smallvec::SmallVec::new();
    let mut scan_bits = 0u8;
    let mut last_iter_step = usize::MAX;
    assert!(
        super::verify_instruction_slow(
            &truncated,
            0,
            word,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        )
        .is_err(),
        "truncated computed-operand opcode must fail verification"
    );
    let mut jumps = smallvec::SmallVec::new();
    let mut scan_bits = 0u8;
    let mut last_iter_step = usize::MAX;
    let result = super::verify_instruction_slow(
        &body,
        0,
        word,
        &mut jumps,
        &mut scan_bits,
        &mut last_iter_step,
    );
    kani::assume(result.is_ok());
    assert!(
        matches!(result, Ok(2)),
        "computed-operand opcode must step two words"
    );
    let regs = Reg3::decode(word);
    let limit = usize::from(max_regs);
    assert!(
        usize::from(regs.a()) < limit,
        "destination register out of bounds"
    );
    assert!(
        usize::from(regs.b()) < limit,
        "first operand register out of bounds"
    );
    assert!(
        usize::from(regs.c()) < limit,
        "second operand register out of bounds"
    );
    kani::cover!(
        usize::from(regs.a()) + 1 == limit && usize::from(regs.c()) + 1 == limit,
        "computed-operand opcode accepts destination and second operand at the highest slot"
    );
}

verify_slow_proof!(
    prove_get_elem_at,
    unwind = 3,
    opcode_stub = crate::compiler::verify::proof::stub_from_u8_get_elem_at,
    {
        prove_base_reg3(Opcode::GetElemAt);
    }
);

verify_slow_proof!(
    prove_set_elem_at,
    unwind = 3,
    opcode_stub = crate::compiler::verify::proof::stub_from_u8_set_elem_at,
    {
        prove_base_reg3(Opcode::SetElemAt);
    }
);

verify_slow_proof!(
    prove_add_wrap,
    unwind = 3,
    opcode_stub = crate::compiler::verify::proof::stub_from_u8_add_wrap,
    {
        assert!(
            crate::tuning::WRAPPED_SUMS,
            "wrapped sums must stay enabled"
        );
        prove_base_reg3(Opcode::AddWrap);
    }
);

verify_slow_proof!(
    prove_set_global_slot,
    unwind = 3,
    opcode_stub = crate::compiler::verify::proof::stub_from_u8_set_global_slot,
    {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let payload: u32 = kani::any();
        let max_regs: u16 = kani::any();
        let atoms_len: u8 = kani::any();
        kani::assume(atoms_len <= 4);
        let word = encode_abx(Opcode::SetGlobalSlot, a, bx);
        let body = ChunkBody {
            max_regs,
            code: Box::new([word, payload, ret_undef()]),
            cold: Some(Box::new(ChunkCold {
                atoms: symbolic_atoms(atoms_len),
                ..ChunkCold::default()
            })),
            ..ChunkBody::default()
        };
        let truncated = ChunkBody {
            max_regs,
            code: Box::new([word]),
            ..ChunkBody::default()
        };
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        assert!(
            super::verify_instruction_slow(
                &truncated,
                0,
                word,
                &mut jumps,
                &mut scan_bits,
                &mut last_iter_step,
            )
            .is_err(),
            "truncated SetGlobalSlot must fail verification"
        );
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let result = super::verify_instruction_slow(
            &body,
            0,
            word,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        kani::assume(result.is_ok());
        assert!(matches!(result, Ok(2)), "SetGlobalSlot must step two words");
        let op = Reg1Bx::decode(word);
        let limit = usize::from(max_regs);
        let atom_idx = (payload & 0xFFFF) as usize;
        assert!(
            usize::from(op.a()) < limit,
            "SetGlobalSlot register out of bounds"
        );
        assert!(
            atom_idx < body.atoms().len(),
            "SetGlobalSlot atom out of bounds"
        );
        kani::cover!(
            usize::from(op.a()) + 1 == limit && atom_idx + 1 == body.atoms().len(),
            "SetGlobalSlot accepts highest register and last atom"
        );
    }
);

verify_slow_proof!(
    prove_compile_lazy,
    unwind = 3,
    opcode_stub = crate::compiler::verify::proof::stub_from_u8_compile_lazy,
    {
        let a: u8 = kani::any();
        let bx: u16 = kani::any();
        let max_regs: u16 = kani::any();
        let word = encode_abx(Opcode::CompileLazy, a, bx);
        let truncated = ChunkBody {
            max_regs,
            code: Box::new([word]),
            ..ChunkBody::default()
        };
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        assert!(
            super::verify_instruction_slow(
                &truncated,
                0,
                word,
                &mut jumps,
                &mut scan_bits,
                &mut last_iter_step,
            )
            .is_err(),
            "truncated CompileLazy must fail verification"
        );
        kani::cover!(
            max_regs >= 1,
            "CompileLazy truncation rejects any nonzero max_regs"
        );
        let payload: u32 = kani::any();
        let body = ChunkBody {
            max_regs,
            code: Box::new([word, payload, ret_undef()]),
            ..ChunkBody::default()
        };
        let mut jumps = smallvec::SmallVec::new();
        let mut scan_bits = 0u8;
        let mut last_iter_step = usize::MAX;
        let result = super::verify_instruction_slow(
            &body,
            0,
            word,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        );
        assert!(
            matches!(result, Ok(2)),
            "CompileLazy must accept and step two words"
        );
        assert!(
            body.lazy_id() == Some(payload),
            "CompileLazy lazy id must equal its payload word"
        );
        kani::cover!(
            max_regs >= 1 && payload != 0,
            "CompileLazy accepts nonzero lazy id"
        );
    }
);

verify_slow_ext_bridge_proof!(prove_ext_slow_bridge, unwind = 3, {
    let raw: u8 = kani::any();
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let ext_ok: bool = kani::any();
    let word = encode_abx(Opcode::Ext, raw, arg0);
    let truncated = ChunkBody {
        max_regs,
        code: Box::new([word]),
        ..ChunkBody::default()
    };
    unsafe {
        EXT_CALLS = 0;
    }
    let mut jumps = smallvec::SmallVec::new();
    let mut scan_bits = 0u8;
    let mut last_iter_step = usize::MAX;
    assert!(
        super::verify_instruction_slow(
            &truncated,
            0,
            word,
            &mut jumps,
            &mut scan_bits,
            &mut last_iter_step,
        )
        .is_err(),
        "truncated Ext must fail verification"
    );
    assert!(
        unsafe { EXT_CALLS } == 0,
        "truncated Ext must not reach verify_ext"
    );
    kani::cover!(
        raw == ExtOp::Nop as u8,
        "truncated Ext covers Nop sub-opcode"
    );
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, payload, ret_undef()]),
        ..ChunkBody::default()
    };
    unsafe {
        EXT_CALLS = 0;
        EXT_PC = usize::MAX;
        EXT_WORD = 0;
        EXT_PAYLOAD = 0;
        EXT_RESULT_OK = ext_ok;
    }
    let mut jumps = smallvec::SmallVec::new();
    let mut scan_bits = 0u8;
    let mut last_iter_step = usize::MAX;
    let result = super::verify_instruction_slow(
        &body,
        0,
        word,
        &mut jumps,
        &mut scan_bits,
        &mut last_iter_step,
    );
    let (calls, pc, seen_word, seen_payload) =
        unsafe { (EXT_CALLS, EXT_PC, EXT_WORD, EXT_PAYLOAD) };
    assert!(calls == 1, "verify_ext must be called exactly once");
    assert!(pc == 0, "verify_ext must receive pc 0");
    assert!(seen_word == word, "verify_ext must receive the Ext word");
    assert!(
        seen_payload == payload,
        "verify_ext must receive the second word"
    );
    let ok = result.is_ok();
    assert!(ok == ext_ok, "verify_ext result must propagate");
    if let Ok(next_pc) = result {
        assert!(next_pc == 2, "Ext must step two words when verified");
    }
    kani::cover!(
        ok && raw == ExtOp::Pow as u8,
        "Ext slow dispatch forwards Pow to verify_ext"
    );
    kani::cover!(
        !ok && !ext_ok,
        "Ext slow dispatch propagates verify_ext rejection"
    );
});

// Every byte is unknown here, which covers more than the proof claims. Otherwise the checker
// walks through all known instructions and takes longer than its time limit on a slow machine.
fn stub_unknown_ext(_byte: u8) -> Option<ExtOp> {
    const _: () = assert!(
        ExtOp::from_byte(25).is_none()
            && ExtOp::from_byte(96).is_none()
            && ExtOp::from_byte(255).is_none()
    );
    None
}

verify_ext_decode_proof!(prove_ext_unknown_rejected, unwind = 3, {
    let raw: u8 = kani::any();
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let word = encode_abx(Opcode::Ext, raw, arg0);
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, payload, ret_undef()]),
        ..ChunkBody::default()
    };
    kani::assume(ExtOp::from_byte(raw).is_none());
    let mut jumps = smallvec::SmallVec::new();
    assert!(
        super::verify_ext(&body, word, payload, 0, &mut jumps).is_err(),
        "unknown Ext sub-opcode must fail verification"
    );
    kani::cover!(raw == 25, "unknown Ext covers byte 25");
    kani::cover!(raw == 96, "unknown Ext covers byte 96");
    kani::cover!(raw == 255, "unknown Ext covers byte 255");
});
