// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, CompareTest, ExtOp, JUMP_WHEN_TRUE, NO_RECEIVER, Opcode,
    PrimKind, RETURN_UNDEFINED, decode_a, decode_b, decode_bx, decode_c, decode_imm8, decode_op,
    decode_sbx, decode_sjx,
};
use crate::compiler::case_table::case_hash;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

use super::dispatch_cold::{
    BackEdges, BackwardOutcome, CompareVerdict, Pin, Resume, backward_slow, binary_const_slow,
    cold_compare, compare_fast, ext_ordered_opcode, ext_strict_not_eq, fast_add, fast_binary_const,
    fast_bit_imm, fast_bit_op, fast_get_elem, fast_mul, fast_mul_imm, fast_read_upval,
    fast_set_elem, fast_sub, fast_write_upval, mod_numbers, read_upval_slow, strict_eq_fast,
    write_upval_slow,
};
use super::call::fast_return;
use super::compare_jumps::{
    compare_slow, compare_values, equals_constant, find_clause, is_prim, load_prims, second_word,
    word_after,
};
use super::fast_ops::loose_eq_fast;
use super::ic::{fast_get_other, fast_set_prop, is_own, view_own};
use super::indexed_ops::{
    Ran, add_wrap_rest, fast_add_wrap, fast_get_at, fast_set_at, get_at_rest, set_at_rest,
};
use super::{CallOutcome, OpResult, ReturnOutcome, RunStep, Vm};

/// Continues in the top frame, whatever it is by now. The loop copies what comes back, as none of
/// its own variables may have an address.
macro_rules! resume_top {
    ($vm:expr, $pin:expr, $pc:expr) => {
        match Resume::top($vm) {
            Some(top) => {
                $pin = top.pin;
                $pc = top.pc;
            }
            None => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_op_result {
    ($vm:expr, $pin:expr, $pc:expr, $result:expr, $dest:expr) => {
        match $result {
            OpResult::Value(value) => $pin.regs = Pin::store_result($vm, $dest, value),
            OpResult::Caught => resume_top!($vm, $pin, $pc),
            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_void_result {
    ($vm:expr, $pin:expr, $pc:expr, $result:expr) => {
        match $result {
            OpResult::Value(_) => $pin.regs = Pin::registers($vm),
            OpResult::Caught => resume_top!($vm, $pin, $pc),
            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_call_result {
    ($vm:expr, $pin:expr, $pc:expr, $result:expr, $dest:expr) => {
        match $result {
            CallOutcome::Value(value) => $pin.regs = Pin::store_result($vm, $dest, value),
            CallOutcome::Pushed | CallOutcome::Caught => resume_top!($vm, $pin, $pc),
            CallOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! backward_jump {
    ($vm:expr, $host:expr, $pin:expr, $ipc:expr, $target:expr, $pc:expr, $rounds:expr,
     $back_edges:expr) => {{
        let target = $target;
        $rounds = $rounds.wrapping_sub(1);
        // Pages always run with a step budget, so this must not leave the loop to count it. The
        // rest, which includes adding up the size of the heap, can wait for a few rounds.
        if $rounds != 0 && $vm.fuel > 1 {
            $vm.fuel -= u64::from($vm.fuel != u64::MAX);
            $pc = target;
        } else {
            let (ipc, to) = ($pin.index($ipc), $pin.index(target));
            let outcome = backward_slow($vm, $host, ipc, to, $rounds, &mut $back_edges);
            $rounds = $back_edges.left;
            match outcome {
                BackwardOutcome::Continue => $pc = target,
                BackwardOutcome::Caught => {
                    resume_top!($vm, $pin, $pc);
                    continue;
                }
                BackwardOutcome::Yield => return RunStep::TierUpYield,
                BackwardOutcome::Return => return RunStep::Return(Value::UNDEFINED),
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
            let result = super::ops::bitwise_slow($vm, $host, Opcode::$op, left, right, ipc);
            apply_op_result!($vm, $pin, $pc, result, a);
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
            let result = super::ops::bitwise_slow($vm, $host, Opcode::$op, left, right, ipc);
            apply_op_result!($vm, $pin, $pc, result, a);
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
            let result = cold_compare($vm, $host, Opcode::$op, left, right, ipc);
            apply_op_result!($vm, $pin, $pc, result, a);
        }
    }};
}

#[inline]
pub(super) fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

#[inline(always)]
pub(super) fn cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}

impl Vm {
    /// Runs bytecode from the top frame until return, exception, or tier-up.
    #[inline(never)]
    pub(crate) fn run_u32(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        // These are all that the loop keeps from one instruction to the next. They have to stay in
        // Wasm locals, so nothing that is not certainly inlined may get the address of one.
        let Some(Resume { mut pin, mut pc }) = Resume::top(self) else {
            return RunStep::Return(Value::UNDEFINED);
        };
        let mut back_edges = BackEdges::new(self.tier_up.threshold);
        let mut rounds = back_edges.left;

        loop {
            let ipc = pc;
            // SAFETY: verify_chunk bounds every jump target and instruction
            // stream inside code, Entry::of checks a terminal Return, and
            // the active frame pins the chunk so code stays resident.
            let word = unsafe { *ipc };
            pc = ipc.wrapping_add(1);
            let op = decode_op(word);
            match op {
                Opcode::Mov => {
                    let a = decode_a(word);
                    let source = usize::from(decode_bx(word));
                    let value = pin.reg(source);
                    pin.set_reg(usize::from(a), value);
                }
                Opcode::LoadConst => {
                    let a = decode_a(word);
                    let value = pin.const_at(usize::from(decode_bx(word)));
                    pin.set_reg(usize::from(a), value);
                }
                Opcode::LoadSmi => {
                    let a = decode_a(word);
                    let value = Value::from_i32(i32::from(decode_bx(word) as i16));
                    pin.set_reg(usize::from(a), value);
                }
                Opcode::LoadPrim => {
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
                Opcode::BitAnd => {
                    bit_arm!(BitAnd, self, host, pin, word, ipc, pc);
                }
                Opcode::BitOr => {
                    bit_arm!(BitOr, self, host, pin, word, ipc, pc);
                }
                Opcode::BitXor => {
                    bit_arm!(BitXor, self, host, pin, word, ipc, pc);
                }
                Opcode::Shl => {
                    bit_arm!(Shl, self, host, pin, word, ipc, pc);
                }
                Opcode::Shr => {
                    bit_arm!(Shr, self, host, pin, word, ipc, pc);
                }
                Opcode::Ushr => {
                    bit_arm!(Ushr, self, host, pin, word, ipc, pc);
                }
                Opcode::Add => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_add(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result = super::ops::add_slow(self, host, left, right, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::Sub => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_sub(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result = super::ops::sub_slow(self, host, left, right, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::Mul => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if let Some(value) = fast_mul(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result = super::ops::mul_slow(self, host, left, right, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::Div => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    if left.is_number() && right.is_number() {
                        let quotient =
                            left.as_f64().unwrap_or(f64::NAN) / right.as_f64().unwrap_or(f64::NAN);
                        pin.set_reg(usize::from(a), Value::from_number(quotient));
                    } else {
                        let result = super::ops::div_slow(self, host, left, right, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::Mod => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    let value = mod_numbers(left, right);
                    if value.is_empty() {
                        let result = super::ops::mod_slow(self, host, left, right, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    } else {
                        pin.set_reg(usize::from(a), value);
                    }
                }
                Opcode::AddIntImm | Opcode::UpdateNumeric => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    if source.is_i32() {
                        let x = source.as_i32_unchecked();
                        let value = match x.checked_add(imm) {
                            Some(sum) => Value::from_i32(sum),
                            None => Value::from_f64((i64::from(x) + i64::from(imm)) as f64),
                        };
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result =
                            super::ops::add_imm_slow(self, host, op, source, imm, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }

                Opcode::Neg => {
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
                        let result = super::ops::neg_slow(self, host, source, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::Not => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_bx(word)));
                    let value = bool_value(!super::ops::to_boolean(self, source));
                    pin.set_reg(usize::from(a), value);
                }
                Opcode::StrictEq => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let right = pin.reg(usize::from(decode_c(word)));
                    let equal = match strict_eq_fast(left, right) {
                        Some(equal) => equal,
                        None => super::ops::strict_eq_value(self, left, right),
                    };
                    pin.set_reg(usize::from(a), bool_value(equal));
                }
                Opcode::Lt => {
                    ordered_arm!(Lt, self, host, pin, word, ipc, pc);
                }
                Opcode::Le => {
                    ordered_arm!(Le, self, host, pin, word, ipc, pc);
                }
                Opcode::Jmp => {
                    jump_delta!(
                        self,
                        host,
                        pin,
                        ipc,
                        decode_sjx(word),
                        pc,
                        rounds,
                        back_edges
                    );
                }
                Opcode::JmpIfFalse => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    if !super::ops::to_boolean(self, value) {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            i32::from(decode_sbx(word)),
                            pc,
                            rounds,
                            back_edges
                        );
                    }
                }
                Opcode::JmpIfTrue => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    if super::ops::to_boolean(self, value) {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            i32::from(decode_sbx(word)),
                            pc,
                            rounds,
                            back_edges
                        );
                    }
                }
                Opcode::LtJmpFalse => {
                    let test = CompareTest::Lt;
                    fused_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                Opcode::LeJmpFalse => {
                    let test = CompareTest::Le;
                    fused_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                Opcode::EqJmpFalse => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(a));
                    let right = pin.reg(usize::from(decode_b(word)));
                    let equal = match strict_eq_fast(left, right) {
                        Some(equal) => equal,
                        None => super::ops::strict_eq_value(self, left, right),
                    };
                    if !equal {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            i32::from(decode_imm8(word)),
                            pc,
                            rounds,
                            back_edges
                        );
                    }
                }
                Opcode::GetPropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let obj = pin.reg(usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    if is_own(cache.aux) {
                        let view = pin.raw(self);
                        if let Some(id) = obj.as_object()
                            && let Some(value) = view_own(self, view, cache, id)
                        {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                    } else {
                        let view = pin.raw(self);
                        if let Some(value) = fast_get_other(self, view, cache, obj) {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                    }
                    let result = super::ic::read_prop_ic(self, host, word, obj, pin.index(ipc));
                    apply_op_result!(self, pin, pc, result, a);
                }
                Opcode::SetPropIc | Opcode::DefinePropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let target = pin.reg(usize::from(a));
                    let value = pin.reg(usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    let view = pin.raw(self);
                    let defines = op == Opcode::DefinePropIc;
                    if fast_set_prop(self, view, cache, target, value, defines) {
                        continue;
                    }
                    let result =
                        super::ic::set_prop_ic(self, host, word, target, value, pin.index(ipc));
                    apply_void_result!(self, pin, pc, result);
                }
                Opcode::GetElem | Opcode::GetElemRef => {
                    let a = decode_a(word);
                    let obj = pin.reg(usize::from(decode_b(word)));
                    let c = usize::from(decode_c(word));
                    let key = pin.reg(c);
                    if let Some(value) = fast_get_elem(self, obj, key) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let slot = self.top_reg_base() + c;
                        let dest = (op == Opcode::GetElemRef).then_some(slot);
                        let result =
                            super::ic::get_elem_slow(self, host, obj, key, dest, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::SetElem => {
                    let a = decode_a(word);
                    let target = pin.reg(usize::from(a));
                    let key = pin.reg(usize::from(decode_b(word)));
                    let value = pin.reg(usize::from(decode_c(word)));
                    if fast_set_elem(self, target, key, value) != Some(true) {
                        let result = super::ic::set_elem_slow(
                            self,
                            host,
                            target,
                            key,
                            value,
                            pin.index(ipc),
                        );
                        apply_void_result!(self, pin, pc, result);
                    }
                }
                Opcode::GetElemAt => {
                    let index = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_get_at(self, pin, word, index) {
                        let ran = get_at_rest(self, word, index, pin.index(ipc), host);
                        after_rest!(self, pin, pc, ran);
                    }
                }
                Opcode::SetElemAt => {
                    let index = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_set_at(self, pin, word, index) {
                        let ran = set_at_rest(self, word, index, pin.index(ipc), host);
                        after_rest!(self, pin, pc, ran);
                    }
                }
                Opcode::AddWrap => {
                    let operand = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_add_wrap(pin, word, operand) {
                        let ran = add_wrap_rest(self, word, operand, pin.index(ipc), host);
                        after_rest!(self, pin, pc, ran);
                    }
                }
                Opcode::GetGlobalSlot => {
                    let a = decode_a(word);
                    let value = self.global_at(decode_bx(word));
                    if !value.is_empty() {
                        pin.set_reg(usize::from(a), value);
                        continue;
                    }
                    let result = cold_ops::read_global(self, host, word, pin.index(ipc));
                    apply_op_result!(self, pin, pc, result, a);
                }
                Opcode::GetGlobalIc => {
                    let a = decode_a(word);
                    let result = cold_ops::read_global(self, host, word, pin.index(ipc));
                    apply_op_result!(self, pin, pc, result, a);
                }
                Opcode::SetGlobalSlot => {
                    let a = decode_a(word);
                    let value = pin.reg(usize::from(a));
                    pc = ipc.wrapping_add(2);
                    if !self.set_global_at(decode_bx(word), value) {
                        let name = second_word(ipc) as u16;
                        let result = cold_ops::write_global(self, host, a, name, pin.index(ipc));
                        apply_void_result!(self, pin, pc, result);
                    }
                }
                Opcode::GetUpval => {
                    let a = decode_a(word);
                    let index = usize::from(decode_bx(word));
                    if let Some(value) = fast_read_upval(pin, self, index) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result = read_upval_slow(self, index, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::SetUpval => {
                    let index = usize::from(decode_bx(word));
                    let value = pin.reg(usize::from(decode_a(word)));
                    if !fast_write_upval(pin, self, index, value) {
                        let result = write_upval_slow(self, index, value, pin.index(ipc));
                        apply_void_result!(self, pin, pc, result);
                    }
                }
                Opcode::Call => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    if decode_c(word) == NO_RECEIVER {
                        pin.set_reg(usize::from(a) + 1, Value::UNDEFINED);
                    }
                    let callee = pin.reg(usize::from(a));
                    let next = pin.index(pc);
                    if let Some(callee_id) = callee.as_object()
                        && let Some(callee) =
                            super::call::push_closure_fast(self, callee_id, a, argc, next)
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    let result =
                        super::call::call_known(self, host, callee, a, argc, pin.index(ipc), next);
                    apply_call_result!(self, pin, pc, result, a);
                }
                Opcode::CallMethodIc => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let c = decode_c(word);
                    let receiver = pin.reg(usize::from(a) + 1);
                    let cache = pin.ic_at(c);
                    let view = pin.raw(self);
                    let next = pin.index(pc);
                    let callee = fast_get_other(self, view, cache, receiver);
                    let Some(callee) = callee else {
                        let result = super::call::call_method_ic(
                            self,
                            host,
                            a,
                            argc,
                            usize::from(c),
                            pin.index(ipc),
                            next,
                        );
                        apply_call_result!(self, pin, pc, result, a);
                        continue;
                    };
                    if let Some(callee_id) = callee.as_object()
                        && let Some(callee) =
                            super::call::push_closure_fast(self, callee_id, a, argc, next)
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    pin.set_reg(usize::from(a), callee);
                    let result =
                        super::call::call_known(self, host, callee, a, argc, pin.index(ipc), next);
                    apply_call_result!(self, pin, pc, result, a);
                }
                Opcode::KeepArguments => {
                    let a = decode_a(word);
                    let result = super::arguments::keep(self, host, decode_b(word), pin.index(ipc));
                    apply_op_result!(self, pin, pc, result, a);
                }
                Opcode::ApplyArguments => {
                    let (a, list) = (decode_a(word), decode_b(word));
                    let next = pin.index(pc);
                    let result =
                        super::call::apply_arguments(self, host, a, list, pin.index(ipc), next);
                    apply_call_result!(self, pin, pc, result, a);
                }
                Opcode::Construct => {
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
                    let result =
                        super::call::construct_ic(self, host, a, argc, pin.index(ipc), next);
                    apply_call_result!(self, pin, pc, result, a);
                }
                Opcode::Return => {
                    let a = decode_a(word);
                    let value = if decode_bx(word) == RETURN_UNDEFINED {
                        Value::UNDEFINED
                    } else {
                        pin.reg(usize::from(a))
                    };
                    if let Some(caller) = fast_return(self, value) {
                        pin = caller.pin;
                        pc = caller.pc;
                        continue;
                    }
                    match super::call::return_value(self, host, value) {
                        ReturnOutcome::Finished(value) => return RunStep::Return(value),
                        ReturnOutcome::Invoked(value) => return RunStep::Return(value),
                        ReturnOutcome::Resumed => {
                            resume_top!(self, pin, pc);
                        }
                        ReturnOutcome::Yield => return RunStep::TierUpYield,
                    }
                }
                Opcode::NewObject => {
                    // An allocation can collect garbage, but only calls make room for registers. So
                    // these are still where they were, and there is no need to look.
                    let object = super::new_object(self, decode_bx(word));
                    pin.set_reg(usize::from(decode_a(word)), object);
                }
                Opcode::BitAndImm => {
                    bit_imm!(BitAnd, self, host, pin, word, ipc, pc);
                }
                Opcode::BitOrImm => {
                    bit_imm!(BitOr, self, host, pin, word, ipc, pc);
                }
                Opcode::BitXorImm => {
                    bit_imm!(BitXor, self, host, pin, word, ipc, pc);
                }
                Opcode::ShlImm => {
                    bit_imm!(Shl, self, host, pin, word, ipc, pc);
                }
                Opcode::ShrImm => {
                    bit_imm!(Shr, self, host, pin, word, ipc, pc);
                }
                Opcode::UshrImm => {
                    bit_imm!(Ushr, self, host, pin, word, ipc, pc);
                }
                Opcode::MulImm => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_c(word));
                    if let Some(value) = fast_mul_imm(left, imm) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result = super::ops::mul_slow(
                            self,
                            host,
                            left,
                            Value::from_i32(imm),
                            pin.index(ipc),
                        );
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::BinaryConst => {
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
                        let result =
                            binary_const_slow(self, host, spec, left, right, pin.index(ipc));
                        apply_op_result!(self, pin, pc, result, a);
                    }
                }
                Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    let payload = second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc.wrapping_add(2);
                    if source.is_i32() {
                        let x = source.as_i32_unchecked();
                        let value = match x.checked_add(imm) {
                            Some(sum) => Value::from_i32(sum),
                            None => Value::from_f64((i64::from(x) + i64::from(imm)) as f64),
                        };
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let result =
                            super::ops::add_imm_slow(self, host, op, source, imm, pin.index(ipc));
                        match result {
                            OpResult::Value(value) => {
                                pin.regs = Pin::store_result(self, a, value);
                            }
                            OpResult::Caught => {
                                resume_top!(self, pin, pc);
                                continue;
                            }
                            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
                        }
                    }
                    jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                }
                Opcode::LtJmpFalseImm => {
                    let test = CompareTest::Lt;
                    imm_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                Opcode::LeJmpFalseImm => {
                    let test = CompareTest::Le;
                    imm_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                Opcode::EqJmpFalseImm => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let imm = Value::from_i32(i32::from(decode_bx(word)));
                    let payload = second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc.wrapping_add(2);
                    let equal = match strict_eq_fast(left, imm) {
                        Some(equal) => equal,
                        None => super::ops::strict_eq_value(self, left, imm),
                    };
                    if !equal {
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                Opcode::CmpJmp => {
                    let right = pin.reg(usize::from(decode_b(word)));
                    test_jump_arm!(self, host, pin, right, word, ipc, pc, rounds, back_edges);
                }
                Opcode::CmpImmJmp => {
                    let right = Value::from_i32(i32::from(decode_bx(word)));
                    test_jump_arm!(self, host, pin, right, word, ipc, pc, rounds, back_edges);
                }
                Opcode::CmpPrimJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if is_prim(left, decode_bx(word)) == (payload & JUMP_WHEN_TRUE != 0) {
                        let delta = super::sign_extend_24(payload) as i32;
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                Opcode::CmpConstJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let right = pin.const_at(usize::from(decode_bx(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    let equal = left.to_bits() == right.to_bits()
                        || ((left.is_string() || left.is_f64())
                            && equals_constant(self, left, right));
                    if equal == (payload & JUMP_WHEN_TRUE != 0) {
                        pc = pc.wrapping_add((payload & !JUMP_WHEN_TRUE) as usize);
                    }
                }
                Opcode::Switch => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    let mask = u32::from(decode_bx(word));
                    let first = second_word(ipc);
                    let mut slot = case_hash(&self.heap.strings, value) & mask;
                    if pin.const_at((first + slot) as usize).to_bits() != value.to_bits() {
                        slot = find_clause(self, first, mask, value);
                    }
                    let distance = decode_sjx(word_after(ipc, 2 + slot));
                    pc = ipc.wrapping_add(3 + slot as usize);
                    pc = pc.wrapping_offset(distance as isize);
                }
                Opcode::LoadPrims => load_prims(self, word),
                Opcode::CompileLazy => {
                    let Some(compiled) =
                        super::lazy::lazy_op(self, second_word(ipc), pin.index(ipc))
                    else {
                        return RunStep::Return(Value::UNDEFINED);
                    };
                    pin = compiled.pin;
                    pc = compiled.pc;
                }
                Opcode::Invalid => return RunStep::Return(Value::UNDEFINED),
                Opcode::Ext => {
                    let op_byte = decode_a(word);
                    let payload = second_word(ipc);
                    if op_byte == ExtOp::CheckTdz as u8 {
                        let value = pin.reg(usize::from(decode_bx(word) as u8));
                        if !value.is_empty() {
                            pc = ipc.wrapping_add(2);
                            continue;
                        }
                    } else if (op_byte == ExtOp::NewClosure as u8
                        || op_byte == ExtOp::CloseUpvals as u8)
                        && super::upvalue::run_in_loop(self, word, payload)
                    {
                        pc = ipc.wrapping_add(2);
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
                            Some(ext_strict_not_eq(self, left, right))
                        }
                        op if op == ExtOp::Eq as u8 || op == ExtOp::NotEq as u8 => {
                            let left = pin.reg(usize::from(payload as u8));
                            let right = pin.reg(usize::from((payload >> 8) as u8));
                            loose_eq_fast(self, left, right)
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
                    }
                    let (outcome, next) =
                        cold_ops::exec_ext(self, host, pin.index(ipc), word, payload);
                    match outcome {
                        super::ExtOutcome::Continue => {
                            pin.regs = Pin::registers(self);
                            pc = pin.address(next);
                        }
                        super::ExtOutcome::Pushed | super::ExtOutcome::Caught => {
                            resume_top!(self, pin, pc);
                        }
                        super::ExtOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
                    }
                }
            }
        }
    }
}

const _: () = assert!(PrimKind::This as u16 == 5);
