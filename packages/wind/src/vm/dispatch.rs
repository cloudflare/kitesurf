// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, CompareTest, ExtOp, JUMP_WHEN_TRUE, NO_RECEIVER, Opcode,
    PrimKind, RETURN_UNDEFINED, decode_a, decode_b, decode_bx, decode_c, decode_imm8, decode_op,
    decode_sbx, decode_sjx, number,
};
use crate::compiler::case_table::case_hash;
use crate::host::HostHooks;
use crate::value::Value;
use super::dispatch_cold::{
    BackEdges, BackwardOutcome, CompareVerdict, Pin, Resume, backward_slow, compare_fast,
    ext_ordered_opcode, ext_strict_not_eq, fast_add, fast_add_imm, fast_binary_const, fast_bit_imm,
    fast_bit_op, fast_div, fast_get_elem, fast_mul, fast_mul_imm, fast_read_upval, fast_set_elem,
    fast_sub, fast_write_upval, mod_numbers, strict_eq_fast,
};
pub(super) use super::dispatch_cold::bool_value;
use super::call::{FastCall, FastReturn, call_known_hint, fast_return, pack_call_one};
use super::frame::METHOD_GET_DST;
use super::compare_jumps::{
    PureEq, compare_slow, compare_values, equals_constant, find_clause, follow_get_prop, is_prim,
    load_prims, raise_fuel_error, second_word, strict_eq_slow, word_after,
};
use super::fast_ops::loose_eq_fast;
use super::ic::{fast_get_other, fast_set_prop, is_own, view_own};
use super::indexed_ops::{
    Ran, add_wrap_rest, fast_add_wrap, fast_get_at, fast_set_at, get_at_rest, set_at_rest,
};
use super::packed::{self, Packed};
use super::{ReturnOutcome, RunStep, Vm};
/// Ends the loop. If something was thrown, the VM holds it, and otherwise the code is damaged.
const ENDED: Option<RunStep> = Some(RunStep::Return(Value::UNDEFINED));

/// Runs a helper and follows the registers if it moved them. That is rare, and comparing two
/// addresses takes half as many loads as finding the registers through the frame every time.
macro_rules! with_registers {
    ($vm:expr, $pin:expr, $result:expr) => {{
        let before = $vm.regs.as_ptr();
        let result = $result;
        if $vm.regs.as_ptr() != before {
            $pin.regs = Pin::registers($vm);
        }
        result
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
/// Applies an accessor fast-path result for a property read.
macro_rules! apply_accessor_get {
    ($vm:expr, $pin:expr, $pc:expr, $entered:expr, $dest:expr) => {{
        match $entered {
            super::call::FastAccessor::None => {}
            super::call::FastAccessor::Resume(packed) => {
                if let Some(callee) = packed.into_option() {
                    $pin = callee.pin;
                    $pc = callee.pc;
                    continue;
                }
            }
            super::call::FastAccessor::Done(result) => {
                apply_op_result!($vm, $pin, Packed::from(result), $dest);
                continue;
            }
        }
    }};
}
/// Applies an accessor fast-path result for a property write.
macro_rules! apply_accessor_set {
    ($vm:expr, $pin:expr, $pc:expr, $entered:expr) => {{
        match $entered {
            super::call::FastAccessor::None => {}
            super::call::FastAccessor::Resume(packed) => {
                if let Some(callee) = packed.into_option() {
                    $pin = callee.pin;
                    $pc = callee.pc;
                    continue;
                }
            }
            super::call::FastAccessor::Done(result) => {
                apply_void_result!($vm, $pin, Packed::from(result));
                continue;
            }
        }
    }};
}
/// Applies an accessor fast-path result for a method call read.
macro_rules! apply_accessor_method {
    ($vm:expr, $host:expr, $pin:expr, $pc:expr, $entered:expr, $receiver:expr, $a:expr,
     $argc:expr, $next:expr) => {{
        match $entered {
            super::call::FastAccessor::None => {}
            super::call::FastAccessor::Resume(packed) => {
                if let Some(callee) = packed.into_option() {
                    $pin = callee.pin;
                    $pc = callee.pc;
                    continue;
                }
            }
            super::call::FastAccessor::Done(result) => {
                let packed = Packed::from(result);
                if !packed.is_value() {
                    return if packed.is_caught() { None } else { ENDED };
                }
                let callee = packed.value();
                let shortcut = match super::call::push_closure_fast::<true>(
                    $vm, callee, $receiver, $a, $argc, $next,
                ) {
                    FastCall::Pushed(resume) => {
                        $pin = resume.pin;
                        $pc = resume.pc;
                        continue;
                    }
                    FastCall::Other(shortcut) => shortcut,
                };
                finish_call_hint!($vm, $host, $pin, callee, $a, $argc, $next, shortcut);
                continue;
            }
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
        let before = $vm.regs.as_ptr();
        let window =
            (($pin.regs as usize).wrapping_sub(before as usize) >> 3) as u32 + u32::from($a);
        let win_sc = u64::from(window) | (u64::from($shortcut) << 32);
        let packed = call_known_hint($vm, $host, $callee, pack_call_one($a, $argc, $next), win_sc);
        if $vm.regs.as_ptr() != before {
            $pin.regs = Pin::registers($vm);
        }
        if packed.is_value() {
            $pin.set_reg(usize::from($a), packed.value());
        } else {
            return if packed.is_caught() { None } else { ENDED };
        }
    }};
}

macro_rules! bail_fuel {
    ($vm:expr, $pin:expr, $ipc:expr) => {{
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
            None => match strict_eq_slow($vm, left, right) {
                PureEq::False => false,
                PureEq::True => true,
                PureEq::OutOfFuel => bail_fuel!($vm, $pin, $ipc),
            },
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
use super::cold_ops;
macro_rules! bit_arm {
    ($op:ident, $vm:expr, $host:expr, $pin:expr, $word:expr, $ipc:expr, $pc:expr) => {{
        let a = decode_a($word);
        let left = $pin.reg(usize::from(decode_b($word)));
        let right = $pin.reg(usize::from(decode_c($word)));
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
        let a = decode_a($word);
        let left = $pin.reg(usize::from(decode_b($word)));
        let imm = i32::from(decode_c($word));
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
        let a = decode_a($word);
        let left = $pin.reg(usize::from(decode_b($word)));
        let right = $pin.reg(usize::from(decode_c($word)));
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

impl Vm {
    /// Runs bytecode from the top frame until return, exception, or tier-up.
    #[inline(always)]
    fn run_u32_body(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        let mut back_edges = BackEdges::new(self.tier_up.threshold);
        let mut rounds = back_edges.left;
        loop {
            if let Some(step) = self.run_frames(host, &mut rounds, &mut back_edges) {
                return step;
            }
            if let Some(promise) = self.pending_rejection.take() {
                crate::builtins::promise::report_deferred_rejection(self, host, promise);
            }
        }
    }

    /// Constant-address loop instance; only `slot::run_bytecode` and `slot::run_outer` call it.
    /// Keeping every caller on `SLOT` lets LLVM fold `self` to `i32.const` and drop checks.
    #[inline(never)]
    pub(super) fn run_u32(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        self.run_u32_body(host)
    }

    /// Fallback loop used only when another realm holds the static slot during a host hook.
    /// Marked cold and size-optimized so single-realm pages never compile it in V8.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn run_u32_slow(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        self.run_u32_body(host)
    }

    /// Runs the loop, following plain calls and returns. `None` means restart in the top frame.
    #[inline(always)]
    fn run_frames(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        rounds: &mut u32,
        back_edges: &mut BackEdges,
    ) -> Option<RunStep> {
        // These are all that the loop keeps from one instruction to the next. They have to stay in
        // Wasm locals, so nothing that is not certainly inlined may get the address of one.
        let Some(Resume { mut pin, mut pc }) = Resume::top(self) else {
            return ENDED;
        };

        loop {
            let ipc = pc;
            // SAFETY: verify_chunk bounds every jump target and instruction
            // stream inside code, Entry::of checks a terminal Return, and
            // the active frame pins the chunk so code stays resident.
            let word = unsafe { *ipc };
            pc = ipc.wrapping_add(1);
            match word as u8 {
                number::Mov => {
                    // Moves often come in rows, so the next one runs without a new dispatch.
                    let mut word = word;
                    loop {
                        let value = pin.reg(usize::from(decode_bx(word)));
                        pin.set_reg(usize::from(decode_a(word)), value);
                        // SAFETY: a move is never the last instruction, so `pc` is inside code.
                        word = unsafe { *pc };
                        if word as u8 != number::Mov {
                            break;
                        }
                        pc = pc.wrapping_add(1);
                    }
                }
                number::LoadConst => {
                    let a = decode_a(word);
                    let value = pin.const_at(usize::from(decode_bx(word)));
                    pin.set_reg(usize::from(a), value);
                }
                number::LoadSmi => {
                    let a = decode_a(word);
                    let value = Value::from_i32(i32::from(decode_bx(word) as i16));
                    pin.set_reg(usize::from(a), value);
                }
                number::LoadPrim => {
                    let a = decode_a(word);
                    let value = match decode_bx(word) {
                        1 => Value::NULL,
                        5 => pin.reg(0),
                        2 => Value::FALSE,
                        3 => Value::TRUE,
                        4 => Value::EMPTY,
                        _ => Value::UNDEFINED,
                    };
                    pin.set_reg(usize::from(a), value);
                }
                number::BitAnd => bit_arm!(BitAnd, self, host, pin, word, ipc, pc),
                number::BitOr => bit_arm!(BitOr, self, host, pin, word, ipc, pc),
                number::BitXor => bit_arm!(BitXor, self, host, pin, word, ipc, pc),
                number::Shl => bit_arm!(Shl, self, host, pin, word, ipc, pc),
                number::Shr => bit_arm!(Shr, self, host, pin, word, ipc, pc),
                number::Ushr => bit_arm!(Ushr, self, host, pin, word, ipc, pc),
                number::Add => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_add(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Sub => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_sub(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::sub_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Mul => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_mul(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::mul_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Div => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_div(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::div_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Mod => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    let value = mod_numbers(left, right);
                    if value.is_empty() {
                        apply_op_result!(
                            self,
                            pin,
                            packed::mod_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    } else {
                        pin.set_reg(usize::from(a), value);
                    }
                }
                number::AddIntImm | number::UpdateNumeric => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    let keep_neg_zero = word as u8 == number::UpdateNumeric;
                    if let Some(value) = fast_add_imm(source, imm, keep_neg_zero) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_imm_slow(
                                self,
                                host,
                                decode_op(word),
                                source,
                                imm,
                                pin.index(ipc)
                            ),
                            a
                        );
                    }
                }

                number::Neg => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_bx(word)));
                    if source.is_i32() {
                        let value = source.as_i32_unchecked();
                        let result = if value == i32::MIN {
                            Value::from_f64(2_147_483_648.0)
                        } else if value == 0 {
                            Value::from_f64(-0.0)
                        } else {
                            Value::from_i32(-value)
                        };
                        pin.set_reg(usize::from(a), result);
                    } else if source.is_f64() {
                        let result = Value::from_f64(-source.as_f64_unchecked());
                        pin.set_reg(usize::from(a), result);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::neg_slow(self, host, source, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Not => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_bx(word)));
                    let value = bool_value(!super::ops::to_boolean(self, source));
                    pin.set_reg(usize::from(a), value);
                }
                number::StrictEq => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    let equal = strict_eq_or_bail!(self, pin, ipc, left, right);
                    pin.set_reg(usize::from(a), bool_value(equal));
                }
                number::Lt => ordered_arm!(Lt, self, host, pin, word, ipc, pc),
                number::Le => ordered_arm!(Le, self, host, pin, word, ipc, pc),
                number::Jmp => {
                    let delta = decode_sjx(word);
                    jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                }
                number::JmpIfFalse => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    if !super::ops::to_boolean(self, value) {
                        let delta = i32::from(decode_sbx(word));
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::JmpIfTrue => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    if super::ops::to_boolean(self, value) {
                        let delta = i32::from(decode_sbx(word));
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::LtJmpFalse => {
                    let test = CompareTest::Lt;
                    fused_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::LeJmpFalse => {
                    let test = CompareTest::Le;
                    fused_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::EqJmpFalse => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(a));
                    let right = pin.reg(usize::from(decode_b(word)));
                    let equal = strict_eq_or_bail!(self, pin, ipc, left, right);
                    if !equal {
                        let delta = i32::from(decode_imm8(word));
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::GetPropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let obj = pin.reg(usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    let slot_aux = cache.slot_aux;
                    if is_own(slot_aux as u32) {
                        let view = pin.raw(self);
                        let value = view_own(self, view.cells, cache.shape, slot_aux, obj);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            pc = follow_get_prop(self, pin, view, pc);
                            continue;
                        }
                    } else {
                        let view = pin.raw(self);
                        let value = fast_get_other(self, view, cache, slot_aux, obj);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                    }
                    apply_accessor_get!(
                        self,
                        pin,
                        pc,
                        super::call::enter_prop_get_fast(
                            self,
                            host,
                            cache,
                            obj,
                            u16::from(a),
                            pin.index(pc),
                        ),
                        a
                    );
                    apply_op_result!(
                        self,
                        pin,
                        packed::read_prop_ic(self, host, word, obj, pin.index(ipc)),
                        a
                    );
                }
                number::SetPropIc | number::DefinePropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let target = pin.reg(usize::from(a));
                    let value = pin.reg(usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    let view = pin.raw(self);
                    let defines = word as u8 == number::DefinePropIc;
                    if fast_set_prop(self, view, cache, target, value, defines) {
                        continue;
                    }
                    if !defines {
                        apply_accessor_set!(
                            self,
                            pin,
                            pc,
                            super::call::enter_prop_set_fast(
                                self,
                                host,
                                cache,
                                target,
                                value,
                                pin.index(pc),
                            )
                        );
                    }
                    apply_void_result!(
                        self,
                        pin,
                        packed::set_prop_ic(self, host, word, target, value, pin.index(ipc))
                    );
                }
                number::GetElem | number::GetElemRef => {
                    let a = decode_a(word);
                    let obj = pin.reg(usize::from(decode_b(word)));
                    let c = usize::from(decode_c(word));
                    let key = pin.reg(c);
                    if let Some(value) = fast_get_elem(self, obj, key) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        // Most other keys are the names of plain properties. Those reads need
                        // nothing from memory but the property, and cannot move the registers.
                        let value = super::ic::get_elem_by_name(self, obj, key);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                        let slot = self.top_reg_base() + c;
                        let dest = (word as u8 == number::GetElemRef).then_some(slot);
                        apply_op_result!(
                            self,
                            pin,
                            packed::get_elem_slow(self, host, obj, key, dest, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::SetElem => {
                    let a = decode_a(word);
                    let target = pin.reg(usize::from(a));
                    let key = pin.reg(usize::from(decode_b(word)));
                    let value = pin.reg(usize::from(decode_c(word)));
                    let stored = fast_set_elem(self, target, key, value) == Some(true)
                        || super::ic::set_elem_by_name(self, target, key, value);
                    if !stored {
                        apply_void_result!(
                            self,
                            pin,
                            packed::set_elem_slow(self, host, target, key, value, pin.index(ipc))
                        );
                    }
                }
                number::GetGlobalSlot | number::GetElemAt => {
                    // Global array reads dominate asm.js code; sharing this arm lets
                    // GetGlobalSlot continue into GetElemAt without duplicating fast_get_at.
                    let (mut ipc, mut word) = (ipc, word);
                    if word as u8 == number::GetGlobalSlot {
                        let a = decode_a(word);
                        let value = self.global_at(decode_bx(word));
                        if value.is_empty() {
                            apply_op_result!(
                                self,
                                pin,
                                packed::read_global(self, host, word, pin.index(ipc)),
                                a
                            );
                            continue;
                        }
                        pin.set_reg(usize::from(a), value);
                        let next = word_after(pc, 0);
                        if next as u8 != number::GetElemAt {
                            continue;
                        }
                        ipc = pc;
                        word = next;
                    }
                    let index = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_get_at(self, pin, word, index) {
                        apply_ran!(
                            self,
                            pin,
                            get_at_rest(self, word, index, pin.index(ipc), host)
                        );
                    }
                }
                number::SetElemAt => {
                    let index = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_set_at(self, pin, word, index) {
                        apply_ran!(
                            self,
                            pin,
                            set_at_rest(self, word, index, pin.index(ipc), host)
                        );
                    }
                }
                number::AddWrap => {
                    let operand = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_add_wrap(pin, word, operand) {
                        apply_ran!(
                            self,
                            pin,
                            add_wrap_rest(self, word, operand, pin.index(ipc), host)
                        );
                    }
                }
                number::GetGlobalIc => {
                    let a = decode_a(word);
                    apply_op_result!(
                        self,
                        pin,
                        packed::read_global(self, host, word, pin.index(ipc)),
                        a
                    );
                }
                number::SetGlobalSlot => {
                    let a = decode_a(word);
                    let value = pin.reg(usize::from(a));
                    pc = ipc.wrapping_add(2);
                    if !self.set_global_at(decode_bx(word), value) {
                        let name = second_word(ipc) as u16;
                        apply_void_result!(
                            self,
                            pin,
                            packed::write_global(self, host, a, name, pin.index(ipc))
                        );
                    }
                }
                number::GetUpval => {
                    let a = decode_a(word);
                    let index = usize::from(decode_bx(word));
                    if let Some(value) = fast_read_upval(pin, self, index) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::read_upval_slow(self, index, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::SetUpval => {
                    let index = usize::from(decode_bx(word));
                    let value = pin.reg(usize::from(decode_a(word)));
                    if !fast_write_upval(pin, self, index, value) {
                        apply_void_result!(
                            self,
                            pin,
                            packed::write_upval_slow(self, index, value, pin.index(ipc))
                        );
                    }
                }
                number::Call => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    if decode_c(word) == NO_RECEIVER {
                        pin.set_reg(usize::from(a) + 1, Value::UNDEFINED);
                    }
                    let callee = pin.reg(usize::from(a));
                    let next = pin.index(pc);
                    let shortcut = match super::call::push_closure_fast::<false>(
                        self,
                        callee,
                        Value::UNDEFINED,
                        a,
                        argc,
                        next,
                    ) {
                        FastCall::Pushed(resume) => {
                            pin = resume.pin;
                            pc = resume.pc;
                            continue;
                        }
                        FastCall::Other(shortcut) => shortcut,
                    };
                    finish_call_hint!(self, host, pin, callee, a, argc, next, shortcut);
                }
                number::CallMethodIc => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let c = decode_c(word);
                    let receiver = pin.reg(usize::from(a) + 1);
                    let cache = pin.ic_at(c);
                    let view = pin.raw(self);
                    let next = pin.index(pc);
                    let callee = fast_get_other(self, view, cache, cache.slot_aux, receiver);
                    if callee.is_empty() {
                        apply_accessor_method!(
                            self,
                            host,
                            pin,
                            pc,
                            super::call::enter_prop_get_fast(
                                self,
                                host,
                                cache,
                                receiver,
                                METHOD_GET_DST | u16::from(a),
                                next,
                            ),
                            receiver,
                            a,
                            argc,
                            next
                        );
                        apply_ran!(
                            self,
                            pin,
                            super::call::call_method_ic(
                                self,
                                host,
                                a,
                                argc,
                                usize::from(c),
                                pin.index(ipc),
                                next,
                            )
                        );
                        continue;
                    }
                    let shortcut = match super::call::push_closure_fast::<true>(
                        self, callee, receiver, a, argc, next,
                    ) {
                        FastCall::Pushed(resume) => {
                            pin = resume.pin;
                            pc = resume.pc;
                            continue;
                        }
                        FastCall::Other(shortcut) => shortcut,
                    };
                    finish_call_hint!(self, host, pin, callee, a, argc, next, shortcut);
                }
                number::KeepArguments => {
                    let a = decode_a(word);
                    apply_op_result!(
                        self,
                        pin,
                        packed::keep(self, host, decode_b(word), pin.index(ipc)),
                        a
                    );
                }
                number::ApplyArguments => {
                    let (a, list) = (decode_a(word), decode_b(word));
                    let next = pin.index(pc);
                    if pin.reg(usize::from(list)).is_undefined()
                        && let Some(callee) =
                            super::call::push_apply_arguments_fast(self, a, next).into_option()
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    apply_ran!(
                        self,
                        pin,
                        super::call::apply_arguments(self, host, a, list, pin.index(ipc), next)
                    );
                }
                number::Construct => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let callee = pin.reg(usize::from(a));
                    let next = pin.index(pc);
                    if let Some(callee_id) = callee.as_object()
                        && let Some(callee) =
                            super::call::push_construct_fast(self, callee_id, a, argc, next)
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    apply_ran!(
                        self,
                        pin,
                        super::call::construct_ic(self, host, a, argc, pin.index(ipc), next)
                    );
                }
                number::Return => {
                    let a = decode_a(word);
                    let bx = decode_bx(word);
                    let value = if bx == 0 {
                        pin.reg(usize::from(a))
                    } else if bx == RETURN_UNDEFINED {
                        Value::UNDEFINED
                    } else {
                        match super::call::return_iter_result(self, a, bx as u8) {
                            super::call::IterReturn::Resumed(caller) => {
                                pin = caller.pin;
                                pc = caller.pc;
                                continue;
                            }
                            super::call::IterReturn::Object(obj) => obj,
                        }
                    };
                    match fast_return(self, value) {
                        FastReturn::Resumed(caller) => {
                            pin = caller.pin;
                            pc = caller.pc;
                            continue;
                        }
                        FastReturn::Rewound => {
                            pc = pin.address(0);
                            continue;
                        }
                        FastReturn::Slow => {}
                    }
                    match super::call::finish_invoked(self, value) {
                        super::call::InvokeReturn::Return => return Some(RunStep::Return(value)),
                        super::call::InvokeReturn::Rewound => {
                            pc = pin.address(0);
                            continue;
                        }
                        super::call::InvokeReturn::Slow => {}
                    }
                    match super::call::return_value(self, host, value) {
                        ReturnOutcome::Finished(value) => return Some(RunStep::Return(value)),
                        ReturnOutcome::Invoked(value) => return Some(RunStep::Return(value)),
                        ReturnOutcome::Rewound => {
                            pc = pin.address(0);
                            continue;
                        }
                        ReturnOutcome::Resumed => return None,
                        ReturnOutcome::Yield => return Some(RunStep::TierUpYield),
                    }
                }
                number::NewObject => {
                    // An allocation can collect garbage, but only calls make room for registers. So
                    // these are still where they were, and there is no need to look.
                    let bx = decode_bx(word);
                    let object = if bx & crate::heap::NEW_OBJECT_LEARN == 0 {
                        super::new_object(self, bx)
                    } else {
                        super::call::instance::new_object_learn(self, word, pin.index(ipc))
                    };
                    pin.set_reg(usize::from(decode_a(word)), object);
                }
                number::BitAndImm => bit_imm!(BitAnd, self, host, pin, word, ipc, pc),
                number::BitOrImm => bit_imm!(BitOr, self, host, pin, word, ipc, pc),
                number::BitXorImm => bit_imm!(BitXor, self, host, pin, word, ipc, pc),
                number::ShlImm => bit_imm!(Shl, self, host, pin, word, ipc, pc),
                number::ShrImm => bit_imm!(Shr, self, host, pin, word, ipc, pc),
                number::UshrImm => bit_imm!(Ushr, self, host, pin, word, ipc, pc),
                number::MulImm => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_c(word));
                    if let Some(value) = fast_mul_imm(left, imm) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::mul_slow(
                                self,
                                host,
                                left,
                                Value::from_i32(imm),
                                pin.index(ipc),
                            ),
                            a
                        );
                    }
                }
                number::BinaryConst => {
                    let a = decode_a(word);
                    let b = decode_b(word);
                    let sub = decode_c(word);
                    let payload = second_word(ipc);
                    let constant = pin.const_at(payload as usize);
                    let operand = pin.reg(usize::from(b));
                    let (left, right) = if sub & BINARY_CONST_LEFT != 0 {
                        (constant, operand)
                    } else {
                        (operand, constant)
                    };
                    let spec = BinaryConstOp::from_u8(sub & !BINARY_CONST_LEFT)
                        .unwrap_or(BinaryConstOp::Add);
                    pc = ipc.wrapping_add(2);
                    if let Some(value) = fast_binary_const(spec, left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::binary_const_slow(
                                self,
                                host,
                                spec,
                                left,
                                right,
                                pin.index(ipc)
                            ),
                            a
                        );
                    }
                }
                number::AddIntImmJmp | number::UpdateNumericJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    let payload = second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc.wrapping_add(2);
                    let keep_neg_zero = word as u8 == number::UpdateNumericJmp;
                    if let Some(value) = fast_add_imm(source, imm, keep_neg_zero) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_imm_slow(
                                self,
                                host,
                                decode_op(word),
                                source,
                                imm,
                                pin.index(ipc)
                            ),
                            a
                        );
                    }
                    jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                }
                number::StepLtJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(a));
                    let limit = pin.reg(usize::from(decode_b(word)));
                    let delta = i32::from(decode_imm8(word));
                    pc = ipc.wrapping_add(2);
                    let jump = if Value::both_i32(source, limit)
                        && source.as_i32_unchecked() != i32::MAX
                    {
                        let next = source.as_i32_unchecked().wrapping_add(1);
                        pin.set_reg(usize::from(a), Value::from_i32(next));
                        // Still run backward_jump! on exit so short loops keep the same
                        // fuel and GC cadence as UpdateNumericJmp followed by LtJmpFalse.
                        if next >= limit.as_i32_unchecked() {
                            2
                        } else {
                            delta
                        }
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_imm_slow(
                                self,
                                host,
                                Opcode::UpdateNumeric,
                                source,
                                1,
                                pin.index(pc.wrapping_sub(2))
                            ),
                            a
                        );
                        delta - 1
                    };
                    let step_ipc = pc.wrapping_sub(2);
                    let target = step_ipc.wrapping_offset(jump as isize);
                    backward_jump!(self, host, pin, step_ipc, target, pc, rounds, back_edges);
                }
                number::LtJmpFalseImm => {
                    let test = CompareTest::Lt;
                    imm_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::LeJmpFalseImm => {
                    let test = CompareTest::Le;
                    imm_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::EqJmpFalseImm => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let imm = Value::from_i32(i32::from(decode_bx(word)));
                    let payload = second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc.wrapping_add(2);
                    let equal = strict_eq_fast(left, imm).unwrap_or(false);
                    if !equal {
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::CmpJmp => {
                    let right = pin.reg(usize::from(decode_b(word)));
                    test_jump_arm!(self, host, pin, right, word, ipc, pc, rounds, back_edges);
                }
                number::CmpImmJmp => {
                    let right = Value::from_i32(i32::from(decode_bx(word)));
                    test_jump_arm!(self, host, pin, right, word, ipc, pc, rounds, back_edges);
                }
                number::CmpPrimJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if is_prim(self, left, decode_bx(word)) == (payload & JUMP_WHEN_TRUE != 0) {
                        let delta = super::sign_extend_24(payload) as i32;
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::CmpConstJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let right = pin.const_at(usize::from(decode_bx(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    let equal = left.to_bits() == right.to_bits()
                        || ((left.is_string() || left.is_f64())
                            && match equals_constant(self, left, right) {
                                PureEq::False => false,
                                PureEq::True => true,
                                PureEq::OutOfFuel => bail_fuel!(self, pin, ipc),
                            });
                    if equal == (payload & JUMP_WHEN_TRUE != 0) {
                        pc = pc.wrapping_add((payload & !JUMP_WHEN_TRUE) as usize);
                    }
                }
                number::Switch => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    let mask = u32::from(decode_bx(word));
                    let first = second_word(ipc);
                    let mut slot = case_hash(&self.heap.strings, value) & mask;
                    if pin.const_at((first + slot) as usize).to_bits() != value.to_bits() {
                        slot = find_clause(self, first, mask, value);
                        if slot == u32::MAX {
                            bail_fuel!(self, pin, ipc);
                        }
                    }
                    let distance = decode_sjx(word_after(ipc, 2 + slot));
                    pc = ipc.wrapping_add(3 + slot as usize);
                    pc = pc.wrapping_offset(distance as isize);
                }
                number::LoadPrims => load_prims(self, word),
                number::CompileLazy => {
                    let started = super::lazy::lazy_op(self, second_word(ipc), pin.index(ipc));
                    return if started { None } else { ENDED };
                }
                number::Ext => {
                    let op_byte = decode_a(word);
                    let payload = second_word(ipc);
                    if op_byte == ExtOp::CheckTdz as u8 {
                        let value = pin.reg(usize::from(decode_bx(word) as u8));
                        if !value.is_empty() {
                            pc = ipc.wrapping_add(2);
                            continue;
                        }
                    } else if op_byte == ExtOp::FindScope as u8 && !self.has_dynamic_binding {
                        pin.set_reg(usize::from(decode_bx(word) as u8), Value::UNDEFINED);
                        pc = ipc.wrapping_add(2 + (payload >> 24) as usize);
                        continue;
                    } else if super::loop_ops::runs_in_loop(op_byte)
                        && let Some(step) = super::loop_ops::run(self, pin, word, payload, ipc)
                    {
                        pc = ipc.wrapping_offset(step.get() as isize);
                        continue;
                    } else if let Some(result) = match op_byte {
                        op if op == ExtOp::Gt as u8 || op == ExtOp::Ge as u8 => {
                            let left = pin.reg(usize::from(payload as u8));
                            let right = pin.reg(usize::from((payload >> 8) as u8));
                            compare_fast(ext_ordered_opcode(op), right, left)
                        }
                        op if op == ExtOp::StrictNotEq as u8 => {
                            let left = pin.reg(usize::from(payload as u8));
                            let right = pin.reg(usize::from((payload >> 8) as u8));
                            ext_strict_not_eq(left, right)
                        }
                        op if op == ExtOp::Eq as u8 || op == ExtOp::NotEq as u8 => {
                            let left = pin.reg(usize::from(payload as u8));
                            let right = pin.reg(usize::from((payload >> 8) as u8));
                            loose_eq_fast(self, left, right)
                                .or_else(|| super::fast_ops::loose_eq_prim(self, left, right))
                                .map(|equal| equal == (op == ExtOp::Eq as u8))
                        }
                        op if op == ExtOp::InstanceOf as u8 => {
                            let left = pin.reg(usize::from(payload as u8));
                            let right = pin.reg(usize::from((payload >> 8) as u8));
                            super::instance_of::instance_of_function(self, left, right)
                        }
                        _ => None,
                    } {
                        pc = ipc.wrapping_add(2);
                        pin.set_reg(usize::from(decode_bx(word) as u8), bool_value(result));
                        continue;
                    } else if op_byte == ExtOp::CheckObject as u8
                        && pin.reg(usize::from(decode_bx(word) as u8)).is_object()
                    {
                        pc = ipc.wrapping_add(2);
                        continue;
                    } else if op_byte == ExtOp::Yield as u8
                        && let Some(next_pc) = super::iter::yield_parked_fast(
                            self,
                            word,
                            pin.reg(usize::from(payload as u8)),
                            ipc,
                        )
                    {
                        pin = self.parked_gen.caller_pin();
                        pc = next_pc.as_ptr().cast_const();
                        continue;
                    } else if op_byte == ExtOp::IterStep as u8
                        && self.parked_gen.is_parked()
                        && let Some(next_pc) = super::iter::resume_parked_fast(self, ipc)
                    {
                        pin = self.parked_gen.gen_pin();
                        pc = next_pc.as_ptr().cast_const();
                        continue;
                    } else if op_byte == ExtOp::IterStep as u8
                        && pin.reg(usize::from(decode_bx(word) >> 8)).is_object()
                    {
                        match super::iter::step_object_iter(self, word, payload, pin.index(ipc)) {
                            0 => return None,
                            2 => {
                                pc = ipc.wrapping_add(2);
                                continue;
                            }
                            _ => {}
                        }
                    } else if op_byte == ExtOp::IterStep as u8
                        && let Some(step) =
                            super::iter::builtin::step_array_iter(self, word, payload)
                    {
                        pc = ipc.wrapping_offset(step.get() as isize);
                        continue;
                    } else if super::call::pushes_ext_frame(op_byte)
                        && let Some(next) = super::call::push_class_ext_resume(
                            self,
                            op_byte,
                            word,
                            payload,
                            pin.index(ipc),
                        )
                    {
                        pin = next.pin;
                        pc = next.pc;
                        continue;
                    }
                    let at = pin.index(ipc);
                    match with_registers!(
                        self,
                        pin,
                        cold_ops::exec_ext(self, host, at, word, payload)
                    ) {
                        cold_ops::MOVED => return None,
                        cold_ops::UNHANDLED => return ENDED,
                        distance => pc = ipc.wrapping_offset(distance as isize),
                    }
                }
                // This is the default of the jump table, which also covers all higher numbers.
                // `verify_chunk` lets none of them through.
                _ => return ENDED,
            }
        }
    }
}

const _: () = assert!(PrimKind::This as u16 == 5);
