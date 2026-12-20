// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    decode_a, decode_b, decode_bx, decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
    ChunkBody, Opcode, PrimKind,
};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ChunkId, Value};

use super::{CallOutcome, OpResult, ReturnOutcome, RunStep, Vm};

macro_rules! reload_top {
    ($vm:expr, $pc:expr, $chunk:expr, $base:expr) => {{
        let frame = $vm.frames[$vm.frames.len() - 1];
        $pc = frame.pc;
        $chunk = frame.chunk;
        $base = frame.reg_base as usize;
    }};
}

macro_rules! apply_op_result {
    ($vm:expr, $result:expr, $pc:expr, $chunk:expr, $base:expr, $dest:expr) => {
        match $result {
            OpResult::Value(value) => {
                let index = $base + usize::from($dest);
                if let Some(slot) = $vm.regs.get_mut(index) {
                    *slot = value;
                }
            }
            OpResult::Caught => reload_top!($vm, $pc, $chunk, $base),
            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_void_result {
    ($vm:expr, $result:expr, $pc:expr, $chunk:expr, $base:expr) => {
        match $result {
            OpResult::Value(_) => {}
            OpResult::Caught => reload_top!($vm, $pc, $chunk, $base),
            OpResult::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! apply_call_result {
    ($vm:expr, $result:expr, $pc:expr, $chunk:expr, $base:expr, $dest:expr) => {
        match $result {
            CallOutcome::Pushed => {
                let frame = $vm.frames[$vm.frames.len() - 1];
                $pc = frame.pc;
                $chunk = frame.chunk;
                $base = frame.reg_base as usize;
            }
            CallOutcome::Value(value) => {
                let index = $base + usize::from($dest);
                if let Some(slot) = $vm.regs.get_mut(index) {
                    *slot = value;
                }
            }
            CallOutcome::Caught => reload_top!($vm, $pc, $chunk, $base),
            CallOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! backward_jump {
    ($vm:expr, $instr_pc:expr, $target:expr, $pc:expr, $chunk:expr, $base:expr,
     $back_edges:expr, $threshold:expr) => {{
        let target = $target;
        if $vm.fuel != u64::MAX {
            $vm.fuel = $vm.fuel.saturating_sub(1);
            if $vm.fuel == 0 {
                match exception::fuel_exhausted($vm, $instr_pc) {
                    OpResult::Caught => {
                        reload_top!($vm, $pc, $chunk, $base);
                        continue;
                    }
                    _ => return RunStep::Return(Value::UNDEFINED),
                }
            }
        }
        $back_edges = $back_edges.saturating_add(1);
        if $back_edges >= $threshold {
            if $vm.tier_up.note_threshold() {
                $vm.tier_up_yields = $vm.tier_up_yields.saturating_add(1);
                let frame_index = $vm.frames.len() - 1;
                $vm.frames[frame_index].pc = target;
                return RunStep::TierUpYield;
            }
            $threshold = u32::MAX;
            $back_edges = 0;
        }
        $pc = target;
    }};
}

use super::cold_ops;
use super::exception;

#[derive(Clone, Copy)]
enum CompareVerdict {
    Bool(bool),
    Caught,
    Unhandled,
}

macro_rules! fused_cmp_arm {
    ($vm:expr, $cmp:expr, $word:expr, $instr_pc:expr, $pc:expr, $chunk:expr,
     $base:expr, $reg_base:expr, $a:expr, $b:expr, $back_edges:expr, $threshold:expr) => {{
        match compare_verdict($vm, $cmp, $reg_base, $a, $b, $instr_pc) {
            CompareVerdict::Bool(true) => {}
            CompareVerdict::Bool(false) => {
                let imm = i32::from(decode_imm8($word));
                let target = ($pc as i32).wrapping_add(imm) as u32;
                if imm < 0 {
                    backward_jump!(
                        $vm,
                        $instr_pc,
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
            }
            CompareVerdict::Caught => reload_top!($vm, $pc, $chunk, $base),
            CompareVerdict::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    }};
}

impl Vm {
    #[inline]
    fn fetch_word(&self, chunk: ChunkId, index: u32) -> Option<u32> {
        let body = self.chunks.get(chunk)?.as_resident()?;
        body.code.get(index as usize).copied()
    }
}

#[inline(always)]
fn read_reg(vm: &Vm, base: usize, index: usize) -> Value {
    vm.regs
        .get(base + index)
        .copied()
        .unwrap_or(Value::UNDEFINED)
}

#[inline(always)]
fn set_reg(vm: &mut Vm, base: usize, index: usize, value: Value) {
    if let Some(slot) = vm.regs.get_mut(base + index) {
        *slot = value;
    }
}

#[inline]
fn const_at(vm: &Vm, chunk: ChunkId, index: usize) -> Option<Value> {
    let body: &ChunkBody = vm.chunks.get(chunk)?.as_resident()?;
    body.consts.get(index).copied()
}

#[inline]
fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn prim_value(kind: u16, this: Value) -> Value {
    match kind {
        0 => Value::UNDEFINED,
        1 => Value::NULL,
        2 => Value::FALSE,
        3 => Value::TRUE,
        4 => Value::EMPTY,
        5 => this,
        _ => Value::UNDEFINED,
    }
}

#[inline]
fn fast_get_elem(vm: &Vm, obj: Value, key: Value) -> Option<Value> {
    let id = obj.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let header = vm.heap.header(id);
    let elements = header.elements?;
    let value = vm.heap.elements.get_elem(elements, index)?;
    if value.is_empty() { None } else { Some(value) }
}

#[inline]
fn fast_set_elem(vm: &mut Vm, target: Value, key: Value, value: Value) -> Option<bool> {
    let id = target.as_object()?;
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return None;
    }
    let index = super::ic::element_value_to_index(vm, key)?;
    let elements = header.elements?;
    Some(vm.heap.elements.set_elem(elements, index, value))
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
        let mut tier_threshold = self.tier_up.threshold;
        let mut back_edges: u32 = 0;

        loop {
            let instr_pc = pc;
            let Some(word) = self.fetch_word(chunk_id, instr_pc) else {
                exception::fetch_error(self, chunk_id, instr_pc);
                return RunStep::Return(Value::UNDEFINED);
            };
            pc = instr_pc + 1;
            let op = decode_op(word);
            let a = decode_a(word);
            let b = decode_b(word);
            let c = decode_c(word);
            match op {
                Opcode::Mov => {
                    let source = usize::from(decode_bx(word));
                    let value = read_reg(self, reg_base, source);
                    set_reg(self, reg_base, usize::from(a), value);
                }
                Opcode::LoadConst => {
                    let value = const_at(self, chunk_id, usize::from(decode_bx(word)))
                        .unwrap_or(Value::UNDEFINED);
                    set_reg(self, reg_base, usize::from(a), value);
                }
                Opcode::LoadSmi => {
                    let value = Value::from_i32(i32::from(decode_bx(word) as i16));
                    set_reg(self, reg_base, usize::from(a), value);
                }
                Opcode::LoadPrim => {
                    let this = read_reg(self, reg_base, 0);
                    let value = prim_value(decode_bx(word), this);
                    set_reg(self, reg_base, usize::from(a), value);
                }
                Opcode::Add => {
                    let left = read_reg(self, reg_base, usize::from(b));
                    let right = read_reg(self, reg_base, usize::from(c));
                    let result = if Value::both_i32(left, right) {
                        let sum = i64::from(left.as_i32_unchecked())
                            + i64::from(right.as_i32_unchecked());
                        if i32::try_from(sum).is_ok() {
                            OpResult::Value(Value::from_i32(sum as i32))
                        } else {
                            OpResult::Value(Value::from_f64(sum as f64))
                        }
                    } else if left.is_number() && right.is_number() {
                        let sum =
                            left.as_f64().unwrap_or(f64::NAN) + right.as_f64().unwrap_or(f64::NAN);
                        OpResult::Value(Value::from_number(sum))
                    } else {
                        super::ops::add_slow(self, left, right, instr_pc)
                    };
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Sub => {
                    let left = read_reg(self, reg_base, usize::from(b));
                    let right = read_reg(self, reg_base, usize::from(c));
                    let result = if Value::both_i32(left, right) {
                        let diff = i64::from(left.as_i32_unchecked())
                            - i64::from(right.as_i32_unchecked());
                        if i32::try_from(diff).is_ok() {
                            OpResult::Value(Value::from_i32(diff as i32))
                        } else {
                            OpResult::Value(Value::from_f64(diff as f64))
                        }
                    } else if left.is_number() && right.is_number() {
                        let diff =
                            left.as_f64().unwrap_or(f64::NAN) - right.as_f64().unwrap_or(f64::NAN);
                        OpResult::Value(Value::from_number(diff))
                    } else {
                        super::ops::sub_slow(self, left, right, instr_pc)
                    };
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Mul => {
                    let left = read_reg(self, reg_base, usize::from(b));
                    let right = read_reg(self, reg_base, usize::from(c));
                    let result = if Value::both_i32(left, right) {
                        let result = mul_i32(left.as_i32_unchecked(), right.as_i32_unchecked());
                        OpResult::Value(result)
                    } else if left.is_number() && right.is_number() {
                        let product =
                            left.as_f64().unwrap_or(f64::NAN) * right.as_f64().unwrap_or(f64::NAN);
                        OpResult::Value(Value::from_number(product))
                    } else {
                        super::ops::mul_slow(self, left, right, instr_pc)
                    };
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Div => {
                    let left = read_reg(self, reg_base, usize::from(b));
                    let right = read_reg(self, reg_base, usize::from(c));
                    let result = if left.is_number() && right.is_number() {
                        let quotient =
                            left.as_f64().unwrap_or(f64::NAN) / right.as_f64().unwrap_or(f64::NAN);
                        OpResult::Value(Value::from_number(quotient))
                    } else {
                        super::ops::div_slow(self, left, right, instr_pc)
                    };
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Mod => {
                    let result = mod_op(self, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::AddIntImm => {
                    let source = read_reg(self, reg_base, usize::from(b));
                    let imm = i32::from(decode_imm8(word));
                    let result = if source.is_i32() {
                        let sum = i64::from(source.as_i32_unchecked()) + i64::from(imm);
                        if i32::try_from(sum).is_ok() {
                            OpResult::Value(Value::from_i32(sum as i32))
                        } else {
                            OpResult::Value(Value::from_f64(sum as f64))
                        }
                    } else {
                        super::ops::add_slow(self, source, Value::from_i32(imm), instr_pc)
                    };
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::BitAnd => {
                    let result = bit_op(self, Opcode::BitAnd, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::BitOr => {
                    let result = bit_op(self, Opcode::BitOr, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::BitXor => {
                    let result = bit_op(self, Opcode::BitXor, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Shl => {
                    let result = shift_op(self, Opcode::Shl, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Shr => {
                    let result = shift_op(self, Opcode::Shr, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Ushr => {
                    let result = shift_op(self, Opcode::Ushr, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Neg => {
                    let source = read_reg(self, reg_base, usize::from(decode_bx(word)));
                    let result = if source.is_i32() {
                        let value = source.as_i32_unchecked();
                        if value == i32::MIN {
                            OpResult::Value(Value::from_f64(2_147_483_648.0))
                        } else {
                            OpResult::Value(Value::from_i32(-value))
                        }
                    } else if source.is_f64() {
                        OpResult::Value(Value::from_f64(-source.as_f64_unchecked()))
                    } else {
                        super::ops::neg_slow(self, source, instr_pc)
                    };
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Not => {
                    let source = read_reg(self, reg_base, usize::from(decode_bx(word)));
                    let value = bool_value(!super::ops::to_boolean(self, source));
                    set_reg(self, reg_base, usize::from(a), value);
                }
                Opcode::StrictEq => {
                    let left = read_reg(self, reg_base, usize::from(b));
                    let right = read_reg(self, reg_base, usize::from(c));
                    let value = bool_value(super::ops::strict_eq_value(self, left, right));
                    set_reg(self, reg_base, usize::from(a), value);
                }
                Opcode::Lt => {
                    let result = compare_op(self, Opcode::Lt, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Le => {
                    let result = compare_op(self, Opcode::Le, reg_base, b, c, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Jmp => {
                    let delta = decode_sjx(word);
                    let target = (pc as i32).wrapping_add(delta) as u32;
                    if delta < 0 {
                        backward_jump!(
                            self,
                            instr_pc,
                            target,
                            pc,
                            chunk_id,
                            reg_base,
                            back_edges,
                            tier_threshold
                        );
                    } else {
                        pc = target;
                    }
                }
                Opcode::JmpIfFalse => {
                    let value = read_reg(self, reg_base, usize::from(a));
                    if !super::ops::to_boolean(self, value) {
                        let delta = decode_sbx(word);
                        let target = (pc as i32).wrapping_add(i32::from(delta)) as u32;
                        if delta < 0 {
                            backward_jump!(
                                self,
                                instr_pc,
                                target,
                                pc,
                                chunk_id,
                                reg_base,
                                back_edges,
                                tier_threshold
                            );
                        } else {
                            pc = target;
                        }
                    }
                }
                Opcode::JmpIfTrue => {
                    let value = read_reg(self, reg_base, usize::from(a));
                    if super::ops::to_boolean(self, value) {
                        let delta = decode_sbx(word);
                        let target = (pc as i32).wrapping_add(i32::from(delta)) as u32;
                        if delta < 0 {
                            backward_jump!(
                                self,
                                instr_pc,
                                target,
                                pc,
                                chunk_id,
                                reg_base,
                                back_edges,
                                tier_threshold
                            );
                        } else {
                            pc = target;
                        }
                    }
                }
                Opcode::LtJmpFalse => {
                    fused_cmp_arm!(
                        self,
                        Opcode::Lt,
                        word,
                        instr_pc,
                        pc,
                        chunk_id,
                        reg_base,
                        reg_base,
                        a,
                        b,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::LeJmpFalse => {
                    fused_cmp_arm!(
                        self,
                        Opcode::Le,
                        word,
                        instr_pc,
                        pc,
                        chunk_id,
                        reg_base,
                        reg_base,
                        a,
                        b,
                        back_edges,
                        tier_threshold
                    );
                }
                Opcode::EqJmpFalse => {
                    let left = read_reg(self, reg_base, usize::from(a));
                    let right = read_reg(self, reg_base, usize::from(b));
                    if !super::ops::strict_eq_value(self, left, right) {
                        let imm = i32::from(decode_imm8(word));
                        let target = (pc as i32).wrapping_add(imm) as u32;
                        if imm < 0 {
                            backward_jump!(
                                self,
                                instr_pc,
                                target,
                                pc,
                                chunk_id,
                                reg_base,
                                back_edges,
                                tier_threshold
                            );
                        } else {
                            pc = target;
                        }
                    }
                }
                Opcode::GetPropIc => {
                    let obj = read_reg(self, reg_base, usize::from(b));
                    let result =
                        super::ic::get_prop_ic(self, host, chunk_id, usize::from(c), obj, instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::SetPropIc => {
                    let target = read_reg(self, reg_base, usize::from(a));
                    let value = read_reg(self, reg_base, usize::from(b));
                    let result = super::ic::set_prop_ic(
                        self,
                        host,
                        chunk_id,
                        usize::from(c),
                        target,
                        value,
                        instr_pc,
                    );
                    apply_void_result!(self, result, pc, chunk_id, reg_base);
                }
                Opcode::GetElem => {
                    let obj = read_reg(self, reg_base, usize::from(b));
                    let key = read_reg(self, reg_base, usize::from(c));
                    if let Some(value) = fast_get_elem(self, obj, key) {
                        set_reg(self, reg_base, usize::from(a), value);
                    } else {
                        let result = super::ic::get_elem_slow(self, host, obj, key, instr_pc);
                        apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::SetElem => {
                    let target = read_reg(self, reg_base, usize::from(a));
                    let key = read_reg(self, reg_base, usize::from(b));
                    let value = read_reg(self, reg_base, usize::from(c));
                    if fast_set_elem(self, target, key, value) != Some(true) {
                        let result =
                            super::ic::set_elem_slow(self, host, target, key, value, instr_pc);
                        apply_void_result!(self, result, pc, chunk_id, reg_base);
                    }
                }
                Opcode::GetGlobalIc => {
                    let result =
                        super::ic::get_global_ic(self, chunk_id, decode_bx(word), instr_pc);
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::GetUpval => {
                    let frame_index = self.frames.len() - 1;
                    let index = usize::from(decode_bx(word));
                    match super::upvalue::read_upval(self, frame_index, index) {
                        Some(value) => set_reg(self, reg_base, usize::from(a), value),
                        None => {
                            let result = exception::upvalue_error(self, instr_pc);
                            apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                        }
                    }
                }
                Opcode::SetUpval => {
                    let frame_index = self.frames.len() - 1;
                    let index = usize::from(decode_bx(word));
                    let value = read_reg(self, reg_base, usize::from(a));
                    if !super::upvalue::write_upval(self, frame_index, index, value) {
                        let result = exception::upvalue_error(self, instr_pc);
                        apply_void_result!(self, result, pc, chunk_id, reg_base);
                    }
                }
                Opcode::Call => {
                    let result = super::call::call_ic(self, host, a, b, instr_pc, pc);
                    apply_call_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::CallMethodIc => {
                    let result =
                        super::call::call_method_ic(self, host, a, b, usize::from(c), instr_pc, pc);
                    apply_call_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Construct => {
                    let result = super::call::construct_ic(self, host, a, b, instr_pc, pc);
                    apply_call_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Return => {
                    let value = read_reg(self, reg_base, usize::from(a));
                    match super::call::return_value(self, value, instr_pc) {
                        ReturnOutcome::Finished(value) => return RunStep::Return(value),
                        ReturnOutcome::Invoked(value) => return RunStep::Return(value),
                        ReturnOutcome::Resumed => reload_top!(self, pc, chunk_id, reg_base),
                    }
                }
                Opcode::NewObject => {
                    let result = super::new_object(self, decode_bx(word));
                    apply_op_result!(self, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Ext => {
                    let outcome = cold_ops::exec_ext(self, host, instr_pc, &mut pc);
                    match outcome {
                        super::ExtOutcome::Continue => {}
                        super::ExtOutcome::Pushed | super::ExtOutcome::Caught => {
                            reload_top!(self, pc, chunk_id, reg_base);
                        }
                        super::ExtOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
                    }
                }
            }
        }
    }
}

fn mul_i32(left: i32, right: i32) -> Value {
    if left == 0 || right == 0 {
        let negative = (left < 0) != (right < 0);
        return if negative {
            Value::from_f64(-0.0)
        } else {
            Value::from_i32(0)
        };
    }
    let product = i64::from(left) * i64::from(right);
    if i32::try_from(product).is_ok() {
        Value::from_i32(product as i32)
    } else {
        Value::from_f64(product as f64)
    }
}

fn compare_fast(op: Opcode, left: Value, right: Value) -> Option<bool> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(if op == Opcode::Lt { x < y } else { x <= y });
    }
    if left.is_number() && right.is_number() {
        let x = left.as_f64().unwrap_or(f64::NAN);
        let y = right.as_f64().unwrap_or(f64::NAN);
        return Some(if op == Opcode::Lt { x < y } else { x <= y });
    }
    None
}

fn cold_compare(vm: &mut Vm, op: Opcode, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if op == Opcode::Lt {
        super::ops::lt_slow(vm, left, right, instr_pc)
    } else {
        super::ops::le_slow(vm, left, right, instr_pc)
    }
}

fn mod_op(vm: &mut Vm, base: usize, b: u8, c: u8, instr_pc: u32) -> OpResult {
    let left = read_reg(vm, base, usize::from(b));
    let right = read_reg(vm, base, usize::from(c));
    if Value::both_i32(left, right) {
        let divisor = right.as_i32_unchecked();
        if divisor == 0 {
            return OpResult::Value(Value::from_f64(f64::NAN));
        }
        let dividend = left.as_i32_unchecked();
        let rem = i64::from(dividend) % i64::from(divisor);
        if rem == 0 && dividend < 0 {
            return OpResult::Value(Value::from_f64(-0.0));
        }
        return OpResult::Value(Value::from_i32(rem as i32));
    }
    if left.is_number() && right.is_number() {
        let rem = left.as_f64().unwrap_or(f64::NAN) % right.as_f64().unwrap_or(f64::NAN);
        return OpResult::Value(Value::from_number(rem));
    }
    super::ops::mod_slow(vm, left, right, instr_pc)
}

fn bit_op(vm: &mut Vm, op: Opcode, base: usize, b: u8, c: u8, instr_pc: u32) -> OpResult {
    let left = read_reg(vm, base, usize::from(b));
    let right = read_reg(vm, base, usize::from(c));
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        let value = match op {
            Opcode::BitAnd => x & y,
            Opcode::BitOr => x | y,
            _ => x ^ y,
        };
        return OpResult::Value(Value::from_i32(value));
    }
    super::ops::bitwise_slow(vm, op, left, right, instr_pc)
}

fn shift_op(vm: &mut Vm, op: Opcode, base: usize, b: u8, c: u8, instr_pc: u32) -> OpResult {
    let left = read_reg(vm, base, usize::from(b));
    let right = read_reg(vm, base, usize::from(c));
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let shift = right.as_i32_unchecked() as u32 & 31;
        let value = match op {
            Opcode::Shl => x.wrapping_shl(shift),
            Opcode::Shr => x.wrapping_shr(shift),
            _ => ((x as u32) >> shift) as i32,
        };
        return OpResult::Value(Value::from_i32(value));
    }
    super::ops::bitwise_slow(vm, op, left, right, instr_pc)
}

fn compare_op(vm: &mut Vm, op: Opcode, base: usize, b: u8, c: u8, instr_pc: u32) -> OpResult {
    let left = read_reg(vm, base, usize::from(b));
    let right = read_reg(vm, base, usize::from(c));
    match compare_fast(op, left, right) {
        Some(value) => OpResult::Value(bool_value(value)),
        None => cold_compare(vm, op, left, right, instr_pc),
    }
}

fn compare_verdict(
    vm: &mut Vm,
    op: Opcode,
    base: usize,
    a: u8,
    b: u8,
    instr_pc: u32,
) -> CompareVerdict {
    let left = read_reg(vm, base, usize::from(a));
    let right = read_reg(vm, base, usize::from(b));
    if let Some(value) = compare_fast(op, left, right) {
        return CompareVerdict::Bool(value);
    }
    match cold_compare(vm, op, left, right, instr_pc) {
        OpResult::Value(value) => CompareVerdict::Bool(super::ops::to_boolean(vm, value)),
        OpResult::Caught => CompareVerdict::Caught,
        OpResult::Unhandled => CompareVerdict::Unhandled,
    }
}

const _: () = assert!(PrimKind::This as u16 == 5);
