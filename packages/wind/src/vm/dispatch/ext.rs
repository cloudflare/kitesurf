// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tier one of `Ext` dispatch inlined into `run_u32`: loop-hot checks, comparisons, and
//! `instanceof` without a root scope. Everything else goes through `vm::ext::exec`.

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
        } else if op_byte == ExtOp::NewClosure as u8 {
            let closure = crate::vm::upvalue::new_closure_fast($vm, payload);
            if !closure.is_empty() {
                $pin.set_reg(usize::from(decode_bx($word) as u8), closure);
                $pc = $ipc.wrapping_add(2);
                continue;
            }
        } else if op_byte == ExtOp::NewConstArray as u8 {
            let array = crate::vm::ext::new_const_array_fast($vm, payload);
            if !array.is_empty() {
                $pin.set_reg(usize::from(decode_bx($word) as u8), array);
                $pc = $ipc.wrapping_add(2);
                continue;
            }
        } else if op_byte == ExtOp::NewArray as u8 {
            let array = with_registers!(
                $vm,
                $pin,
                crate::vm::ext::new_array_direct($vm, $pin, payload)
            );
            $pin.set_reg(usize::from(decode_bx($word) as u8), array);
            $pc = $ipc.wrapping_add(2);
            continue;
        } else if op_byte == ExtOp::BitNot as u8 {
            let value = $pin.reg(usize::from(payload as u8));
            if value.is_i32() {
                $pin.set_reg(
                    usize::from(decode_bx($word) as u8),
                    Value::from_i32(!value.as_i32_unchecked()),
                );
                $pc = $ipc.wrapping_add(2);
                continue;
            } else if value.is_f64() {
                let int = crate::builtins::number_ops::to_int32(value.as_f64_unchecked());
                $pin.set_reg(usize::from(decode_bx($word) as u8), Value::from_i32(!int));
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
        } else if op_byte == ExtOp::FindScope as u8 && !$vm.has_dynamic_binding {
            $pin.set_reg(usize::from(decode_bx($word) as u8), Value::UNDEFINED);
            $pc = $ipc.wrapping_add(2 + (payload >> 24) as usize);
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
        } else if op_byte == ExtOp::ForInNext as u8 || op_byte == ExtOp::ForInStart as u8 {
            let step = crate::vm::iter::for_in_fast($vm, $pin, $word, payload);
            if step != 0 {
                $pc = $ipc.wrapping_offset(step as isize);
                continue;
            }
        } else if op_byte == ExtOp::GetArgumentsLength as u8 {
            let arg0 = decode_bx($word);
            let list_reg = (arg0 >> 8) as u8;
            if (list_reg == 0 || $pin.reg(usize::from(list_reg)).is_undefined())
                && let Some(frame) = $vm.frames.last()
            {
                let len = usize::from(frame.argc()).saturating_sub(payload as usize) as i32;
                $pin.set_reg(usize::from(arg0 as u8), Value::from_i32(len));
                $pc = $ipc.wrapping_add(2);
                continue;
            }
        } else if op_byte == ExtOp::GetArgument as u8 {
            let arg0 = decode_bx($word);
            let list_reg = (arg0 >> 8) as u8;
            if $pin.reg(usize::from(list_reg)).is_undefined()
                && let Some(frame) = $vm.frames.last()
            {
                let key = if payload & crate::vm::arguments::ARG_INDEX_IMM != 0 {
                    Value::from_i32((payload & 0xFFFF) as i32)
                } else {
                    $pin.reg(usize::from(payload as u8))
                };
                let leading = if payload & crate::vm::arguments::ARG_REST != 0 {
                    ((payload >> 23) & 0xFF) as usize
                } else {
                    0
                };
                if let Some(index) = key.as_i32()
                    && index >= 0
                    && (index as usize) < usize::from(frame.argc()).saturating_sub(leading)
                {
                    $pin.set_reg(
                        usize::from(arg0 as u8),
                        $pin.reg(1 + leading + index as usize),
                    );
                    $pc = $ipc.wrapping_add(2);
                    continue;
                }
            }
        } else if op_byte == ExtOp::RestParams as u8 {
            let arg0 = decode_bx($word);
            let mode = (arg0 >> 8) as u8;
            if mode != 0
                && let Some(frame) = $vm.frames.last()
            {
                let dst = usize::from(arg0 as u8);
                if mode == crate::compiler::bytecode::REST_LENGTH_ONLY {
                    let len = usize::from(frame.argc()).saturating_sub(payload as usize) as i32;
                    $pin.set_reg(dst, Value::from_i32(len));
                    $pc = $ipc.wrapping_add(2);
                    continue;
                } else if mode == crate::compiler::bytecode::REST_MATERIALIZE {
                    if !$pin.reg(dst).is_undefined() {
                        $pc = $ipc.wrapping_add(2);
                        continue;
                    }
                } else if frame.argc() <= u16::from(mode) {
                    $pin.set_reg(dst, Value::UNDEFINED);
                    $pc = $ipc.wrapping_add(2);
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
