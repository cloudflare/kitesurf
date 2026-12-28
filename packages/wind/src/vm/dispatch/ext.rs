// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tier one of the `Ext` dispatch, inlined into the interpreter loop: the three extended
//! instructions that run once per value without a root scope. Everything else is one call to
//! `vm::ext::exec`.

macro_rules! ext_arm {
    ($vm:expr, $host:expr, $pin:expr, $word:expr, $ipc:expr, $pc:expr) => {{
        let op_byte = decode_a($word);
        let payload = second_word($ipc);
        if op_byte == ExtOp::CheckTdz as u8 {
            let value = $pin.reg(usize::from(decode_bx($word) as u8));
            if !value.is_empty() {
                $pc = $ipc.wrapping_add(2);
                continue;
            }
        } else if op_byte == ExtOp::Yield as u8 {
            if $vm.parked_gen.is_some()
                && let Some(next_pc) = crate::vm::iter::yield_parked_running(
                    $vm,
                    $word,
                    $pin.reg(usize::from(payload as u8)),
                    $ipc,
                )
            {
                $pin = $vm.parked_gen.caller_pin();
                $pc = next_pc.as_ptr().cast_const();
                continue;
            }
            if let Some(next_pc) = crate::vm::iter::park_first_yield(
                $vm,
                $word,
                $pin.reg(usize::from(payload as u8)),
                $ipc,
            ) {
                $pin = $vm.parked_gen.caller_pin();
                $pc = next_pc.as_ptr().cast_const();
                continue;
            }
        } else if op_byte == ExtOp::IterStep as u8 {
            if $vm.parked_gen.is_some()
                && let Some(next_pc) = crate::vm::iter::resume_parked_fast($vm, $ipc)
            {
                $pin = $vm.parked_gen.gen_pin();
                $pc = next_pc.as_ptr().cast_const();
                continue;
            }
            let iter_val = $pin.reg(usize::from(decode_bx($word) >> 8));
            match crate::vm::iter::step_iter_fast(
                $vm,
                $pin,
                $word,
                payload,
                $pin.index($ipc),
                iter_val,
            ) {
                i32::MIN => return None,
                0 => {}
                step => {
                    $pc = $ipc.wrapping_offset(step as isize);
                    continue;
                }
            }
        }
        let at = $pin.index($ipc);
        // A resume that stays in this frame carries a pc the frame has not stored, so the pin
        // and pc are taken here instead of reloading the frame on `MOVED`.
        if crate::vm::call::pushes_ext_frame(op_byte)
            && let Some(next) =
                crate::vm::call::push_class_ext_resume($vm, op_byte, $word, payload, at)
                    .into_option()
        {
            $pin = next.pin;
            $pc = next.pc;
            continue;
        }
        match with_registers!(
            $vm,
            $pin,
            crate::vm::ext::exec($vm, $host, $pin, at, $word, payload)
        ) {
            crate::vm::ext::MOVED => return None,
            crate::vm::ext::UNHANDLED => return ENDED,
            distance => $pc = $ipc.wrapping_offset(distance as isize),
        }
    }};
}
