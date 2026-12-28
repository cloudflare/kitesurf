// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_chunk_bridge_proof!(prove_slow_dispatch_verify_chunk, unwind = 4, {
    let op_choice: u8 = kani::any();
    kani::assume(op_choice < 6);
    let op = match op_choice {
        0 => Opcode::GetElemAt,
        1 => Opcode::SetElemAt,
        2 => Opcode::AddWrap,
        3 => Opcode::SetGlobalSlot,
        4 => Opcode::CompileLazy,
        _ => Opcode::Ext,
    };
    let a: u8 = kani::any();
    let b: u8 = kani::any();
    let c: u8 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let slow_ok: bool = kani::any();
    let word = encode_abc(op, a, b, c);
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, payload, ret_undef()]),
        ..ChunkBody::default()
    };
    unsafe {
        DECODE_STEP = 0;
        SLOW_CALLS = 0;
        SLOW_PC = usize::MAX;
        SLOW_WORD = 0;
        SLOW_RESULT_OK = slow_ok;
    }
    let res = super::verify_chunk(&body);
    let (calls, pc, seen_word) = unsafe { (SLOW_CALLS, SLOW_PC, SLOW_WORD) };
    if res.is_ok() {
        assert!(calls == 1, "verify_chunk must dispatch to slow once");
        assert!(pc == 0, "verify_chunk must dispatch slow at pc 0");
        assert!(seen_word == word, "verify_chunk must forward the word");
        assert!(slow_ok, "verify_chunk must reject slow errors");
        assert!(max_regs >= 1, "verify_chunk requires a register");
    }
    if !slow_ok {
        assert!(
            res.is_err(),
            "slow error must propagate through verify_chunk"
        );
    }
    kani::cover!(
        res.is_ok() && op == Opcode::Ext,
        "verify_chunk accepts Ext through slow dispatch"
    );
    kani::cover!(
        res.is_ok() && op == Opcode::SetGlobalSlot,
        "verify_chunk accepts SetGlobalSlot through slow dispatch"
    );
    kani::cover!(
        res.is_err() && !slow_ok && max_regs >= 1,
        "verify_chunk propagates slow rejection with a valid frame"
    );
});
