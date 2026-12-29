
        } else if op_byte == ExtOp::Yield as u8 {
            if $vm.parked_gen.is_some()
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
        }
        let at = $pin.index($ipc);
        // A resume that stays in this frame carries a pc the frame has not stored, so the pin
        // and pc are taken here instead of reloading the frame on `MOVED`.
        if crate::vm::call::pushes_ext_frame(op_byte)
            && let Some(next) =
                crate::vm::call::push_class_ext_resume($vm, op_byte, $word, payload, at)
                    .into_option()
            crate::vm::ext::exec($vm, $host, $pin, at, $word, payload)
            crate::vm::ext::MOVED => return None,
            crate::vm::ext::UNHANDLED => return ENDED,
