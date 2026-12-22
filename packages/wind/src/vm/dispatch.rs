// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, CompareTest, ExtOp, JUMP_WHEN_TRUE, NO_RECEIVER, Opcode,
    PrimKind, RETURN_UNDEFINED, decode_a, decode_b, decode_bx, decode_c, decode_imm8, decode_op,
    decode_sbx, decode_sjx,
};
use crate::host::HostHooks;
use crate::tuning;
use crate::value::{ObjectId, Value};

use super::dispatch_cold::{
    BACK_EDGES_PER_CHECK, BackEdges, BackwardOutcome, CompareVerdict, Pin, backward_slow,
    binary_const_slow, compare_fast, compare_op, compare_verdict, ext_ordered_opcode,
    ext_strict_not_eq, fast_add, fast_binary_const, fast_bit_imm, fast_bit_op, fast_get_elem,
    fast_mul, fast_mul_imm, fast_read_upval, fast_set_elem, fast_sub, fast_write_upval, mod_op,
    strict_eq_fast,
};
use super::call::fast_return;
use super::compare_jumps::{compare_slow, compare_values, is_prim};
use super::fast_ops::loose_eq_fast;
use super::ic::{fast_get_other, fast_set_prop, is_own, view_own};
use super::indexed_ops::{self, Ran};
use super::{CallOutcome, OpResult, ReturnOutcome, RunStep, Vm};

macro_rules! reload_top {
    ($vm:expr, $pin:expr, $pc:expr, $chunk:expr, $base:expr) => {
        if !$pin.reload_top($vm, &mut $chunk, &mut $pc, &mut $base) {
            return RunStep::Return(Value::UNDEFINED);
        }
    };
}

macro_rules! apply_op_result {
    ($vm:expr, $pin:expr, $result:expr, $pc:expr, $chunk:expr, $base:expr, $dest:expr) => {
        match $result {
            OpResult::Value(value) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                let index = $base + usize::from($dest);
                if index < $vm.regs.len() {
                    $pin.set_reg(index, value);
                }
            }
            OpResult::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_void_result {
    ($vm:expr, $pin:expr, $result:expr, $pc:expr, $chunk:expr, $base:expr) => {
        match $result {
            OpResult::Value(_) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
            }
            OpResult::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_call_result {
    ($vm:expr, $pin:expr, $result:expr, $pc:expr, $chunk:expr, $base:expr, $dest:expr) => {
        match $result {
            CallOutcome::Value(value) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                let index = $base + usize::from($dest);
                if index < $vm.regs.len() {
                    $pin.set_reg(index, value);
                }
            }
            CallOutcome::Pushed | CallOutcome::Caught => {
                reload_top!($vm, $pin, $pc, $chunk, $base)
            }
            CallOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! backward_jump {
    ($vm:expr, $host:expr, $pin:expr, $ipc:expr, $target:expr, $pc:expr, $chunk:expr, $base:expr,
     $back_edges:expr, $threshold:expr) => {{
        let target = $target;
        $back_edges.count = $back_edges.count.wrapping_add(1);
        // Pages always run with a step budget, so this must not leave the loop to count it. The
        // rest, which includes adding up the size of the heap, can wait for a few rounds.
        if $back_edges.count != $back_edges.next_check && $vm.fuel > 1 {
            $vm.fuel -= u64::from($vm.fuel != u64::MAX);
            $pc = target;
        } else {
            let count = $back_edges.count;
            $back_edges.next_check = count.wrapping_add(BACK_EDGES_PER_CHECK).min($threshold);
            match backward_slow($vm, $host, $ipc, target, count, $threshold) {
                BackwardOutcome::Continue => {
                    $pc = target;
                    $pin.reload_cells($vm);
                }
                BackwardOutcome::Caught => {
                    reload_top!($vm, $pin, $pc, $chunk, $base);
                    continue;
                }
                BackwardOutcome::Yield => return RunStep::TierUpYield,
                BackwardOutcome::Return => return RunStep::Return(Value::UNDEFINED),
            }
        }
    }};
}

macro_rules! jump_delta {
    ($vm:expr, $host:expr, $pin:expr, $ipc:expr, $delta:expr, $pc:expr, $chunk:expr, $base:expr,
     $back_edges:expr, $threshold:expr) => {{
        let delta = $delta;
        let target = ($pc as i32).wrapping_add(delta) as u32;
        if delta < 0 {
            backward_jump!(
                $vm,
                $host,
                $pin,
                $ipc,
                target,
                $pc,
                $chunk,
                $base,
                $back_edges,
                $threshold
            );
        } else {
            $pc = target;
        }
    }};
}

use super::cold_ops;
use super::exception;

macro_rules! bit_arm {
    ($op:ident, $vm:expr, $host:expr, $pin:expr, $word:expr, $reg_base:expr, $ipc:expr,
     $pc:expr, $chunk:expr) => {{
        let a = decode_a($word);
        let left = $pin.reg($reg_base + usize::from(decode_b($word)));
        let right = $pin.reg($reg_base + usize::from(decode_c($word)));
        if let Some(value) = fast_bit_op(Opcode::$op, left, right) {
            $pin.set_reg($reg_base + usize::from(a), value);
        } else {
            let result = super::ops::bitwise_slow($vm, $host, Opcode::$op, left, right, $ipc);
            apply_op_result!($vm, $pin, result, $pc, $chunk, $reg_base, a);
        }
    }};
}

macro_rules! bit_imm {
    ($op:ident, $vm:expr, $h:expr, $pin:expr, $word:expr, $reg_base:expr, $ipc:expr,
     $pc:expr, $chunk:expr) => {{
        let a = decode_a($word);
        let left = $pin.reg($reg_base + usize::from(decode_b($word)));
        let imm = i32::from(decode_c($word));
        if let Some(value) = fast_bit_imm(Opcode::$op, left, imm) {
            $pin.set_reg($reg_base + usize::from(a), value);
        } else {
            let imm_val = Value::from_i32(imm);
            let result = super::ops::bitwise_slow($vm, $h, Opcode::$op, left, imm_val, $ipc);
            apply_op_result!($vm, $pin, result, $pc, $chunk, $reg_base, a);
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
        if self.frames.is_empty() {
            return RunStep::Return(Value::UNDEFINED);
        }
        let top = self.frames[self.frames.len() - 1];
        let mut chunk_id = top.chunk;
        let mut reg_base = top.reg_base as usize;
        let mut pc = top.pc;
        let tier_threshold = self.tier_up.threshold;
        let mut back_edges = BackEdges::START;
        let Some(mut pin) = Pin::new(self) else {
            exception::fetch_error(self, chunk_id, pc);
            return RunStep::Return(Value::UNDEFINED);
        };

        loop {
            let ipc = pc;
            // SAFETY: verify_chunk bounds every jump target and instruction
            // stream inside code, Entry::of checks a terminal Return, and
            // the active frame pins the chunk so code stays resident.
            let word = unsafe { *pin.code.add(ipc as usize) };
            pc = ipc + 1;
            let op = decode_op(word);
            match op {
                Opcode::Mov => {
                    let a = decode_a(word);
                    let source = usize::from(decode_bx(word));
                    let value = pin.reg(reg_base + source);
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::LoadConst => {
                    let a = decode_a(word);
                    let value = pin.const_at(decode_bx(word));
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::LoadSmi => {
                    let a = decode_a(word);
                    let value = Value::from_i32(i32::from(decode_bx(word) as i16));
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::LoadPrim => {
                    let a = decode_a(word);
                    let value = match decode_bx(word) {
                        1 => Value::NULL,
                        5 => pin.reg(reg_base),
                        2 => Value::FALSE,
                        3 => Value::TRUE,
                        4 => Value::EMPTY,
                        _ => Value::UNDEFINED,
                    };
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::BitAnd => {
                    bit_arm!(BitAnd, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::BitOr => {
                    bit_arm!(BitOr, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::BitXor => {
                    bit_arm!(BitXor, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::Shl => {
                    bit_arm!(Shl, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::Shr => {
                    bit_arm!(Shr, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::Ushr => {
                    bit_arm!(Ushr, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::Add => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_add(left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::add_slow(self, host, left, right, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Sub => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_sub(left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::sub_slow(self, host, left, right, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Mul => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_mul(left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::mul_slow(self, host, left, right, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Div => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if left.is_number() && right.is_number() {
                        let quotient =
                            left.as_f64().unwrap_or(f64::NAN) / right.as_f64().unwrap_or(f64::NAN);
                        pin.set_reg(reg_base + usize::from(a), Value::from_number(quotient));
                    } else {
                        let result = super::ops::div_slow(self, host, left, right, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Mod => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    let result = mod_op(self, host, left, right, ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::AddIntImm | Opcode::UpdateNumeric => {
                    let a = decode_a(word);
                    let source = pin.reg(reg_base + usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    if source.is_i32() {
                        let x = source.as_i32_unchecked();
                        let value = match x.checked_add(imm) {
                            Some(sum) => Value::from_i32(sum),
                            None => Value::from_f64((i64::from(x) + i64::from(imm)) as f64),
                        };
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::add_imm_slow(self, host, op, source, imm, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }

                Opcode::Neg => {
                    let a = decode_a(word);
                    let source = pin.reg(reg_base + usize::from(decode_bx(word)));
                    if source.is_i32() {
                        let value = source.as_i32_unchecked();
                        let result = if value == i32::MIN {
                            Value::from_f64(2_147_483_648.0)
                        } else if value == 0 {
                            Value::from_f64(-0.0)
                        } else {
                            Value::from_i32(-value)
                        };
                        pin.set_reg(reg_base + usize::from(a), result);
                    } else if source.is_f64() {
                        let result = Value::from_f64(-source.as_f64_unchecked());
                        pin.set_reg(reg_base + usize::from(a), result);
                    } else {
                        let result = super::ops::neg_slow(self, host, source, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Not => {
                    let a = decode_a(word);
                    let source = pin.reg(reg_base + usize::from(decode_bx(word)));
                    let value = bool_value(!super::ops::to_boolean(self, source));
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::StrictEq => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    let equal = match strict_eq_fast(left, right) {
                        Some(equal) => equal,
                        None => super::ops::strict_eq_value(self, left, right),
                    };
                    pin.set_reg(reg_base + usize::from(a), bool_value(equal));
                }
                Opcode::Lt => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    let result = compare_op(self, host, Opcode::Lt, left, right, ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Le => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    let result = compare_op(self, host, Opcode::Le, left, right, ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Jmp => {
                    jump_delta!(
                        self,
                        host,
                        pin,
                        ipc,
                        decode_sjx(word),
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::JmpIfFalse => {
                    let value = pin.reg(reg_base + usize::from(decode_a(word)));
                    if !super::ops::to_boolean(self, value) {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            i32::from(decode_sbx(word)),
                            pc,
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    }
                }
                Opcode::JmpIfTrue => {
                    let value = pin.reg(reg_base + usize::from(decode_a(word)));
                    if super::ops::to_boolean(self, value) {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            i32::from(decode_sbx(word)),
                            pc,
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    }
                }
                Opcode::LtJmpFalse => {
                    fused_cmp_arm!(
                        self,
                        host,
                        pin,
                        Opcode::Lt,
                        word,
                        ipc,
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::LeJmpFalse => {
                    fused_cmp_arm!(
                        self,
                        host,
                        pin,
                        Opcode::Le,
                        word,
                        ipc,
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::EqJmpFalse => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(a));
                    let right = pin.reg(reg_base + usize::from(decode_b(word)));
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
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    }
                }
                Opcode::GetPropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let obj = pin.reg(reg_base + usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    if is_own(cache.aux) {
                        if let Some(id) = obj.as_object()
                            && let Some(value) = view_own(self, pin.raw(), cache, id)
                        {
                            pin.set_reg(reg_base + usize::from(a), value);
                            continue;
                        }
                    } else if let Some(value) = fast_get_other(self, pin.raw(), cache, obj) {
                        pin.set_reg(reg_base + usize::from(a), value);
                        continue;
                    }
                    let result = super::ic::read_prop_ic(self, host, chunk_id, word, obj, ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::SetPropIc | Opcode::DefinePropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let target = pin.reg(reg_base + usize::from(a));
                    let value = pin.reg(reg_base + usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    let defines = op == Opcode::DefinePropIc;
                    if fast_set_prop(self, &mut pin, cache, target, value, defines) {
                        continue;
                    }
                    let result =
                        super::ic::set_prop_ic(self, host, chunk_id, word, target, value, ipc);
                    apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                }
                Opcode::GetElem | Opcode::GetElemRef => {
                    let a = decode_a(word);
                    let obj = pin.reg(reg_base + usize::from(decode_b(word)));
                    let slot = reg_base + usize::from(decode_c(word));
                    let key = pin.reg(slot);
                    if let Some(value) = fast_get_elem(&pin, self, obj, key) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let dest = (op == Opcode::GetElemRef).then_some(slot);
                        let result = super::ic::get_elem_slow(self, host, obj, key, dest, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::SetElem => {
                    let a = decode_a(word);
                    let target = pin.reg(reg_base + usize::from(a));
                    let key = pin.reg(reg_base + usize::from(decode_b(word)));
                    let value = pin.reg(reg_base + usize::from(decode_c(word)));
                    if fast_set_elem(&pin, self, target, key, value) != Some(true) {
                        let result = super::ic::set_elem_slow(self, host, target, key, value, ipc);
                        apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                    }
                }
                Opcode::GetElemAt => get_at!(self, host, pin, word, ipc, pc, chunk_id, reg_base),
                Opcode::SetElemAt => set_at!(self, host, pin, word, ipc, pc, chunk_id, reg_base),
                Opcode::AddWrap => add_wrap!(self, host, pin, word, ipc, pc, chunk_id, reg_base),
                Opcode::GetGlobalSlot => {
                    let a = decode_a(word);
                    let value = self.global_at(decode_bx(word));
                    if !value.is_empty() {
                        pin.set_reg(reg_base + usize::from(a), value);
                        continue;
                    }
                    let result = cold_ops::read_global(self, host, word, ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::GetGlobalIc => {
                    let a = decode_a(word);
                    let result = cold_ops::read_global(self, host, word, ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::SetGlobalSlot => {
                    let a = decode_a(word);
                    let value = pin.reg(reg_base + usize::from(a));
                    pc = ipc + 2;
                    if !self.set_global_at(decode_bx(word), value) {
                        let name = pin.second_word(ipc) as u16;
                        let result = cold_ops::write_global(self, host, a, name, ipc);
                        apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                    }
                }
                Opcode::GetUpval => {
                    let a = decode_a(word);
                    let index = usize::from(decode_bx(word));
                    match fast_read_upval(&pin, self, index) {
                        Some(value) => pin.set_reg(reg_base + usize::from(a), value),
                        None => {
                            let frame_index = self.frames.len() - 1;
                            match super::upvalue::read_upval(self, frame_index, index) {
                                Some(value) => {
                                    pin.set_reg(reg_base + usize::from(a), value);
                                }
                                None => {
                                    let result = exception::upvalue_error(self, ipc);
                                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                                }
                            }
                        }
                    }
                }
                Opcode::SetUpval => {
                    let a = decode_a(word);
                    let index = usize::from(decode_bx(word));
                    let value = pin.reg(reg_base + usize::from(a));
                    if !fast_write_upval(&pin, self, index, value) {
                        let frame_index = self.frames.len() - 1;
                        if !super::upvalue::write_upval(self, frame_index, index, value) {
                            let result = exception::upvalue_error(self, ipc);
                            apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                        }
                    }
                }
                Opcode::Call => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    if decode_c(word) == NO_RECEIVER {
                        pin.set_reg(reg_base + usize::from(a) + 1, Value::UNDEFINED);
                    }
                    let callee = pin.reg(reg_base + usize::from(a));
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) = super::call::push_closure_fast(
                            self, &mut pin, callee_id, reg_base, a, argc, pc,
                        )
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        continue;
                    }
                    let result = super::call::call_known(self, host, callee, a, argc, ipc, pc);
                    apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::CallMethodIc => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let c = decode_c(word);
                    let receiver = pin.reg(reg_base + usize::from(a) + 1);
                    let cache = pin.ic_at(c);
                    let callee = super::ic::fast_get_other(self, pin.raw(), cache, receiver);
                    let Some(callee) = callee else {
                        let result = super::call::call_method_ic(
                            self,
                            host,
                            a,
                            argc,
                            usize::from(c),
                            ipc,
                            pc,
                        );
                        apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                        continue;
                    };
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) = super::call::push_closure_fast(
                            self, &mut pin, callee_id, reg_base, a, argc, pc,
                        )
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        continue;
                    }
                    pin.set_reg(reg_base + usize::from(a), callee);
                    let result = super::call::call_known(self, host, callee, a, argc, ipc, pc);
                    apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::KeepArguments => {
                    let a = decode_a(word);
                    let result = super::arguments::keep(self, host, decode_b(word), ipc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::ApplyArguments => {
                    let (a, list) = (decode_a(word), decode_b(word));
                    let result =
                        super::call::apply_arguments(self, host, &mut pin, a, list, ipc, pc);
                    apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Construct => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let callee = pin.reg(reg_base + usize::from(a));
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) = super::call::push_construct_fast(
                            self, &mut pin, callee_id, reg_base, a, argc, pc,
                        )
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        continue;
                    }
                    let result = super::call::construct_ic(self, host, a, argc, ipc, pc);
                    apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Return => {
                    let a = decode_a(word);
                    let value = if decode_bx(word) == RETURN_UNDEFINED {
                        Value::UNDEFINED
                    } else {
                        pin.reg(reg_base + usize::from(a))
                    };
                    if fast_return(self, &mut pin, value, &mut pc, &mut chunk_id, &mut reg_base) {
                        continue;
                    }
                    match super::call::return_value(self, host, value) {
                        ReturnOutcome::Finished(value) => return RunStep::Return(value),
                        ReturnOutcome::Invoked(value) => return RunStep::Return(value),
                        ReturnOutcome::Resumed => {
                            reload_top!(self, pin, pc, chunk_id, reg_base);
                        }
                        ReturnOutcome::Yield => return RunStep::TierUpYield,
                    }
                }
                Opcode::NewObject => {
                    let a = decode_a(word);
                    let result = super::new_object(self, decode_bx(word));
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::BitAndImm => {
                    bit_imm!(BitAnd, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::BitOrImm => {
                    bit_imm!(BitOr, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::BitXorImm => {
                    bit_imm!(BitXor, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::ShlImm => {
                    bit_imm!(Shl, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::ShrImm => {
                    bit_imm!(Shr, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::UshrImm => {
                    bit_imm!(Ushr, self, host, pin, word, reg_base, ipc, pc, chunk_id);
                }
                Opcode::MulImm => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let imm = i32::from(decode_c(word));
                    if let Some(value) = fast_mul_imm(left, imm) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::mul_slow(self, host, left, Value::from_i32(imm), ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::BinaryConst => {
                    let a = decode_a(word);
                    let b = decode_b(word);
                    let sub = decode_c(word);
                    let payload = pin.second_word(ipc);
                    let constant = pin.const_at(payload as u16);
                    let operand = pin.reg(reg_base + usize::from(b));
                    let (left, right) = if sub & BINARY_CONST_LEFT != 0 {
                        (constant, operand)
                    } else {
                        (operand, constant)
                    };
                    let spec = BinaryConstOp::from_u8(sub & !BINARY_CONST_LEFT)
                        .unwrap_or(BinaryConstOp::Add);
                    pc = ipc + 2;
                    if let Some(value) = fast_binary_const(spec, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = binary_const_slow(self, host, spec, left, right, ipc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(reg_base + usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    let payload = pin.second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc + 2;
                    let mut did_jump = true;
                    if source.is_i32() {
                        let x = source.as_i32_unchecked();
                        let value = match x.checked_add(imm) {
                            Some(sum) => Value::from_i32(sum),
                            None => Value::from_f64((i64::from(x) + i64::from(imm)) as f64),
                        };
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::add_imm_slow(self, host, op, source, imm, ipc);
                        match result {
                            OpResult::Value(value) => {
                                pin.reload_regs(self);
                                pin.reload_cells(self);
                                pin.set_reg(reg_base + usize::from(a), value);
                            }
                            OpResult::Caught => {
                                reload_top!(self, pin, pc, chunk_id, reg_base);
                                did_jump = false;
                            }
                            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
                        }
                    }
                    if did_jump {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            delta,
                            pc,
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    }
                }
                Opcode::LtJmpFalseImm => {
                    imm_cmp_arm!(
                        Opcode::Lt,
                        self,
                        host,
                        pin,
                        word,
                        ipc,
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::LeJmpFalseImm => {
                    imm_cmp_arm!(
                        Opcode::Le,
                        self,
                        host,
                        pin,
                        word,
                        ipc,
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::EqJmpFalseImm => {
                    let left = pin.reg(reg_base + usize::from(decode_a(word)));
                    let imm = Value::from_i32(i32::from(decode_bx(word)));
                    let payload = pin.second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc + 2;
                    let equal = match strict_eq_fast(left, imm) {
                        Some(equal) => equal,
                        None => super::ops::strict_eq_value(self, left, imm),
                    };
                    if !equal {
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            delta,
                            pc,
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    }
                }
                Opcode::CmpJmp => {
                    let right = pin.reg(reg_base + usize::from(decode_b(word)));
                    test_jump_arm!(
                        self,
                        host,
                        pin,
                        right,
                        word,
                        ipc,
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::CmpImmJmp => {
                    let right = Value::from_i32(i32::from(decode_bx(word)));
                    test_jump_arm!(
                        self,
                        host,
                        pin,
                        right,
                        word,
                        ipc,
                        pc,
                        chunk_id,
                        reg_base,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::CmpPrimJmp => {
                    let left = pin.reg(reg_base + usize::from(decode_a(word)));
                    let payload = pin.second_word(ipc);
                    pc = ipc + 2;
                    if is_prim(left, decode_bx(word)) == (payload & JUMP_WHEN_TRUE != 0) {
                        let delta = super::sign_extend_24(payload) as i32;
                        jump_delta!(
                            self,
                            host,
                            pin,
                            ipc,
                            delta,
                            pc,
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    }
                }
                Opcode::CompileLazy => {
                    if !super::lazy::lazy_op(
                        &mut pin,
                        self,
                        ipc,
                        &mut chunk_id,
                        &mut pc,
                        &mut reg_base,
                    ) {
                        return RunStep::Return(Value::UNDEFINED);
                    }
                }
                Opcode::Invalid => return RunStep::Return(Value::UNDEFINED),
                Opcode::Ext => {
                    let op_byte = decode_a(word);
                    let payload = pin.second_word(ipc);
                    if op_byte == ExtOp::CheckTdz as u8 {
                        let value = pin.reg(reg_base + usize::from(decode_bx(word) as u8));
                        if !value.is_empty() {
                            pc = ipc + 2;
                            continue;
                        }
                    } else if (op_byte == ExtOp::NewClosure as u8
                        || op_byte == ExtOp::CloseUpvals as u8)
                        && super::upvalue::run_in_loop(self, reg_base, word, payload)
                    {
                        pc = ipc + 2;
                        pin.reload_cells(self);
                        continue;
                    } else if let Some(result) = match op_byte {
                        op if op == ExtOp::Gt as u8 || op == ExtOp::Ge as u8 => {
                            let left = pin.reg(reg_base + usize::from(payload as u8));
                            let right = pin.reg(reg_base + usize::from((payload >> 8) as u8));
                            compare_fast(ext_ordered_opcode(op), right, left)
                        }
                        op if op == ExtOp::StrictNotEq as u8 => {
                            let left = pin.reg(reg_base + usize::from(payload as u8));
                            let right = pin.reg(reg_base + usize::from((payload >> 8) as u8));
                            Some(ext_strict_not_eq(self, left, right))
                        }
                        op if op == ExtOp::Eq as u8 || op == ExtOp::NotEq as u8 => {
                            let left = pin.reg(reg_base + usize::from(payload as u8));
                            let right = pin.reg(reg_base + usize::from((payload >> 8) as u8));
                            loose_eq_fast(self, left, right)
                                .map(|equal| equal == (op == ExtOp::Eq as u8))
                        }
                        op if op == ExtOp::InstanceOf as u8 => {
                            let left = pin.reg(reg_base + usize::from(payload as u8));
                            let right = pin.reg(reg_base + usize::from((payload >> 8) as u8));
                            super::instance_of::instance_of_function(self, left, right)
                        }
                        _ => None,
                    } {
                        pc = ipc + 2;
                        pin.set_reg(
                            reg_base + usize::from(decode_bx(word) as u8),
                            bool_value(result),
                        );
                        continue;
                    }
                    let outcome = cold_ops::exec_ext(self, host, ipc, &mut pc, word, payload);
                    match outcome {
                        super::ExtOutcome::Continue => {
                            pin.reload_regs(self);
                            pin.reload_cells(self);
                        }
                        super::ExtOutcome::Pushed | super::ExtOutcome::Caught => {
                            reload_top!(self, pin, pc, chunk_id, reg_base);
                        }
                        super::ExtOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
                    }
                }
            }
        }
    }
}

const _: () = assert!(PrimKind::This as u16 == 5);
