// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
        } else if op_byte == ExtOp::FindScope as u8 && !$vm.has_dynamic_binding {
            $pin.set_reg(usize::from(decode_bx($word) as u8), Value::UNDEFINED);
            $pc = $ipc.wrapping_add(2 + (payload >> 24) as usize);
            continue;
        }
        if $vm.parked_gen.is_some() {
            if op_byte == ExtOp::Yield as u8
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
            if op_byte == ExtOp::IterStep as u8
                && let Some(next_pc) = crate::vm::iter::resume_parked_fast($vm, $ipc)
            {
                $pin = $vm.parked_gen.gen_pin();
                $pc = next_pc.as_ptr().cast_const();
                continue;
            }
        }
        if crate::vm::loop_ops::runs_in_loop(op_byte)
            && let Some(step) = crate::vm::loop_ops::run($vm, $pin, $word, payload, $ipc)
        {
            $pc = $ipc.wrapping_offset(step.get() as isize);
            continue;
        } else if let Some(result) = match op_byte {
            op if op == ExtOp::Gt as u8 || op == ExtOp::Ge as u8 => {
                let left = $pin.reg(usize::from(payload as u8));
                let right = $pin.reg(usize::from((payload >> 8) as u8));
                compare_fast(ext_ordered_opcode(op), right, left)
            }
            op if op == ExtOp::StrictNotEq as u8 => {
                let left = $pin.reg(usize::from(payload as u8));
                let right = $pin.reg(usize::from((payload >> 8) as u8));
                ext_strict_not_eq(left, right)
            }
            op if op == ExtOp::Eq as u8 || op == ExtOp::NotEq as u8 => {
                let left = $pin.reg(usize::from(payload as u8));
                let right = $pin.reg(usize::from((payload >> 8) as u8));
                loose_eq_fast($vm, left, right)
                    .or_else(|| crate::vm::fast_ops::loose_eq_prim($vm, left, right))
                    .map(|equal| equal == (op == ExtOp::Eq as u8))
            }
            op if op == ExtOp::InstanceOf as u8 => {
                let left = $pin.reg(usize::from(payload as u8));
                let right = $pin.reg(usize::from((payload >> 8) as u8));
                crate::vm::instance_of::instance_of_function($vm, left, right)
            }
            _ => None,
        } {
            $pc = $ipc.wrapping_add(2);
            $pin.set_reg(usize::from(decode_bx($word) as u8), bool_value(result));
            continue;
        } else if op_byte == ExtOp::CheckObject as u8
            && $pin.reg(usize::from(decode_bx($word) as u8)).is_object()
        {
            $pc = $ipc.wrapping_add(2);
            continue;
        } else if op_byte == ExtOp::Yield as u8
            && let Some(next_pc) = crate::vm::iter::park_first_yield(
                $vm,
                $word,
                $pin.reg(usize::from(payload as u8)),
                $ipc,
            )
        {
            $pin = $vm.parked_gen.caller_pin();
            $pc = next_pc.as_ptr().cast_const();
            continue;
        } else if op_byte == ExtOp::IterStep as u8 {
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
        } else if crate::vm::call::pushes_ext_frame(op_byte)
            && let Some(next) = crate::vm::call::push_class_ext_resume(
                $vm,
                op_byte,
                $word,
                payload,
                $pin.index($ipc),
            )
            .into_option()
        {
            $pin = next.pin;
            $pc = next.pc;
            continue;
        }
        let at = $pin.index($ipc);
        match with_registers!(
            $vm,
            $pin,
            cold_ops::exec_ext($vm, $host, at, $word, payload)
        ) {
            cold_ops::MOVED => return None,
            cold_ops::UNHANDLED => return ENDED,
            distance => $pc = $ipc.wrapping_offset(distance as isize),
        }
    }};
}
