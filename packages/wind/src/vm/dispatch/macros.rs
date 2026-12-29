// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/// Runs a slow helper and refreshes `pin.regs` with fresh provenance after any `vm.regs` move.
/// Native marks the branch cold and reloads from `top_reg_base` so no offset crosses the call.
macro_rules! with_registers {
    ($vm:expr, $pin:expr, $result:expr) => {{
        #[cfg(not(target_arch = "wasm32"))]
        {
            core::hint::cold_path();
            let result = $result;
            $pin.regs = $vm.regs.as_mut_ptr().wrapping_add($vm.top_reg_base());
            result
        }
        #[cfg(target_arch = "wasm32")]
        {
            let offset = $pin.regs.addr().wrapping_sub($vm.regs.as_ptr().addr());
            let result = $result;
            $pin.regs = $vm.regs.as_mut_ptr().wrapping_byte_add(offset);
            result
        }
    }};
}
macro_rules! apply_op_result {
    ($vm:expr, $pin:expr, $result:expr, $dest:expr) => {{
        let packed: Packed = with_registers!($vm, $pin, $result);
        if packed.is_value() {
            $pin.set_reg(usize::from($dest), packed.value());
        } else {
            return if packed.is_caught() { None } else { ENDED };
        }
    }};
}
macro_rules! apply_void_result {
    ($vm:expr, $pin:expr, $result:expr) => {{
        let packed: Packed = with_registers!($vm, $pin, $result);
        if !packed.is_value() {
            return if packed.is_caught() { None } else { ENDED };
        }
    }};
}
/// For helpers that stored their own result, so they only report how they ended.
macro_rules! apply_ran {
    ($vm:expr, $pin:expr, $ran:expr) => {
        match with_registers!($vm, $pin, $ran) {
            Ran::Done => {}
            Ran::Caught => return None,
            Ran::Unhandled => return ENDED,
        }
    };
}

macro_rules! finish_call_hint {
    ($vm:expr, $host:expr, $pin:expr, $callee:expr, $a:expr, $argc:expr, $next:expr, $shortcut:expr) => {{
        let offset = $pin.regs.addr().wrapping_sub($vm.regs.as_ptr().addr());
        let window = (offset >> 3) as u32 + u32::from($a);
        let win_sc = u64::from(window) | (u64::from($shortcut) << 32);
        let packed = call_known_hint($vm, $host, $callee, pack_call_one($a, $argc, $next), win_sc);
        $pin.regs = $vm.regs.as_mut_ptr().wrapping_byte_add(offset);
        if packed.is_value() {
            $pin.set_reg(usize::from($a), packed.value());
        } else {
            return if packed.is_caught() { None } else { ENDED };
        }
    }};
}

macro_rules! bail_fuel {
    ($vm:expr, $pin:expr, $ipc:expr) => {{
        #[cfg(not(target_arch = "wasm32"))]
        core::hint::cold_path();
        return if raise_fuel_error($vm, $pin.index($ipc)) {
            None
        } else {
            ENDED
        };
    }};
}

macro_rules! strict_eq_or_bail {
    ($vm:expr, $pin:expr, $ipc:expr, $left:expr, $right:expr) => {{
        let left = $left;
        let right = $right;
        match strict_eq_fast(left, right) {
            Some(equal) => equal,
            None => {
                #[cfg(not(target_arch = "wasm32"))]
                core::hint::cold_path();
                match strict_eq_slow($vm, left, right) {
                    PureEq::False => false,
                    PureEq::True => true,
                    PureEq::OutOfFuel => bail_fuel!($vm, $pin, $ipc),
                }
            }
        }
    }};
}

macro_rules! backward_jump {
    ($vm:expr, $host:expr, $pin:expr, $ipc:expr, $target:expr, $pc:expr, $rounds:expr,
     $back_edges:expr) => {{
        let target = $target;
        *$rounds = $rounds.wrapping_sub(1);
        // Pages always run with a step budget, so this must not leave the loop to count it. The
        // rest, which includes adding up the size of the heap, can wait for a few rounds.
        if *$rounds != 0 && $vm.fuel > 1 {
            $vm.fuel -= u64::from($vm.fuel != u64::MAX);
            $pc = target;
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            core::hint::cold_path();
            let (ipc, to) = ($pin.index($ipc), $pin.index(target));
            let outcome = backward_slow($vm, $host, ipc, to, *$rounds, $back_edges);
            *$rounds = $back_edges.left;
            match outcome {
                BackwardOutcome::Continue => $pc = target,
                BackwardOutcome::Caught => return None,
                BackwardOutcome::Yield => return Some(RunStep::TierUpYield),
                BackwardOutcome::Return => return ENDED,
            }
        }
    }};
}
macro_rules! jump_delta {
    ($vm:expr, $host:expr, $pin:expr, $ipc:expr, $delta:expr, $pc:expr, $rounds:expr,
     $back_edges:expr) => {{
        let delta: i32 = $delta;
        let target = $pc.wrapping_offset(delta as isize);
        if delta < 0 {
            backward_jump!($vm, $host, $pin, $ipc, target, $pc, $rounds, $back_edges);
        } else {
            $pc = target;
        }
    }};
}

macro_rules! bit_arm {
    ($op:ident, $vm:expr, $host:expr, $pin:expr, $word:expr, $ipc:expr, $pc:expr) => {{
        let op = Reg3::decode($word);
        let a = op.a();
        let left = $pin.reg(usize::from(op.b()));
        let right = $pin.reg(usize::from(op.c()));
        if let Some(value) = fast_bit_op(Opcode::$op, left, right) {
            $pin.set_reg(usize::from(a), value);
        } else {
            let ipc = $pin.index($ipc);
            apply_op_result!(
                $vm,
                $pin,
                packed::bitwise_slow($vm, $host, Opcode::$op, left, right, ipc),
                a
            );
        }
    }};
}
macro_rules! bit_imm {
    ($op:ident, $vm:expr, $host:expr, $pin:expr, $word:expr, $ipc:expr, $pc:expr) => {{
        let op = Reg2ImmU8::decode($word);
        let a = op.a();
        let left = $pin.reg(usize::from(op.b()));
        let imm = i32::from(op.imm());
        if let Some(value) = fast_bit_imm(Opcode::$op, left, imm) {
            $pin.set_reg(usize::from(a), value);
        } else {
            let ipc = $pin.index($ipc);
            let right = Value::from_i32(imm);
            apply_op_result!(
                $vm,
                $pin,
                packed::bitwise_slow($vm, $host, Opcode::$op, left, right, ipc),
                a
            );
        }
    }};
}
macro_rules! ordered_arm {
    ($op:ident, $vm:expr, $host:expr, $pin:expr, $word:expr, $ipc:expr, $pc:expr) => {{
        let op = Reg3::decode($word);
        let a = op.a();
        let left = $pin.reg(usize::from(op.b()));
        let right = $pin.reg(usize::from(op.c()));
        if let Some(result) = compare_fast(Opcode::$op, left, right) {
            $pin.set_reg(usize::from(a), bool_value(result));
        } else {
            let ipc = $pin.index($ipc);
            apply_op_result!(
                $vm,
                $pin,
                packed::cold_compare($vm, $host, Opcode::$op, left, right, ipc),
                a
            );
        }
    }};
}
