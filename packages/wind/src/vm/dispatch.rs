// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, ExtOp, IcKind, Opcode, PrimKind, decode_a, decode_b,
    decode_bx, decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::dispatch_cold::{
    BackwardOutcome, CompareVerdict, Pin, backward_slow, binary_const_slow, compare_fast,
    compare_op, compare_verdict, ext_ordered_opcode, ext_strict_not_eq, fast_add,
    fast_binary_const, fast_bit_imm, fast_bit_op, fast_get_elem, fast_mul, fast_mul_imm,
    fast_read_upval, fast_return, fast_set_elem, fast_sub, fast_write_upval, mod_op,
    own_inline_get, strict_eq_fast,
};
use super::ic::{fast_get_other, fast_set_prop};
use super::{CallOutcome, OpResult, ReturnOutcome, RunStep, Vm};

impl Pin {
    #[cold]
    #[inline(never)]
    fn reload_after_exception(
        &mut self,
        vm: &mut Vm,
        chunk: &mut ChunkId,
        pc: &mut u32,
        base: &mut usize,
    ) -> bool {
        let Some(frame) = vm.frames.last().copied() else {
            return false;
        };
        *pc = frame.pc;
        *chunk = frame.chunk;
        *base = frame.reg_base as usize;
        if !self.reload_chunk(vm, frame.chunk) {
            exception::fetch_error(vm, frame.chunk, frame.pc);
            return false;
        }
        self.reload_regs(vm);
        self.reload_cells(vm);
        self.reload_closure(vm, frame.closure);
        true
    }
}

macro_rules! reload_top {
    ($vm:expr, $pin:expr, $pc:expr, $chunk:expr, $base:expr) => {
        if !$pin.reload_after_exception($vm, &mut $chunk, &mut $pc, &mut $base) {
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
            CallOutcome::Pushed => {
                if !$pin.reload_chunk_into($vm, &mut $chunk, &mut $pc, &mut $base) {
                    exception::fetch_error($vm, $chunk, $pc);
                    return RunStep::Return(Value::UNDEFINED);
                }
            }
            CallOutcome::Value(value) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                let index = $base + usize::from($dest);
                if index < $vm.regs.len() {
                    $pin.set_reg(index, value);
                }
            }
            CallOutcome::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            CallOutcome::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    };
}

macro_rules! backward_jump {
    ($vm:expr, $pin:expr, $instr_pc:expr, $target:expr, $pc:expr, $chunk:expr, $base:expr,
     $back_edges:expr, $threshold:expr) => {{
        let target = $target;
        if $vm.fuel != u64::MAX || $back_edges.wrapping_add(1) >= $threshold {
            match backward_slow(
                $vm,
                $instr_pc,
                target,
                &mut $pc,
                &mut $back_edges,
                &mut $threshold,
            ) {
                BackwardOutcome::Continue => {}
                BackwardOutcome::Caught => {
                    reload_top!($vm, $pin, $pc, $chunk, $base);
                    continue;
                }
                BackwardOutcome::Yield => return RunStep::TierUpYield,
                BackwardOutcome::Return => return RunStep::Return(Value::UNDEFINED),
            }
        } else {
            $back_edges = $back_edges.wrapping_add(1);
            $pc = target;
        }
    }};
}

use super::cold_ops;
use super::exception;

impl Pin {
    #[inline(always)]
    fn reload_chunk_into(
        &mut self,
        vm: &mut Vm,
        chunk: &mut ChunkId,
        pc: &mut u32,
        base: &mut usize,
    ) -> bool {
        let Some(frame) = vm.frames.last().copied() else {
            return false;
        };
        *pc = frame.pc;
        *chunk = frame.chunk;
        *base = frame.reg_base as usize;
        let ok = self.reload_chunk(vm, frame.chunk);
        self.reload_regs(vm);
        self.reload_cells(vm);
        self.reload_closure(vm, frame.closure);
        ok
    }
}

macro_rules! bit_arm {
    ($op:ident, $vm:expr, $pin:expr, $word:expr, $reg_base:expr, $instr_pc:expr, $pc:expr,
     $chunk:expr) => {{
        let a = decode_a($word);
        let left = $pin.reg($reg_base + usize::from(decode_b($word)));
        let right = $pin.reg($reg_base + usize::from(decode_c($word)));
        if let Some(value) = fast_bit_op(Opcode::$op, left, right) {
            $pin.set_reg($reg_base + usize::from(a), value);
        } else {
            let result = super::ops::bitwise_slow($vm, Opcode::$op, left, right, $instr_pc);
            apply_op_result!($vm, $pin, result, $pc, $chunk, $reg_base, a);
        }
    }};
}

macro_rules! bit_imm_arm {
    ($op:ident, $vm:expr, $pin:expr, $word:expr, $reg_base:expr, $instr_pc:expr, $pc:expr,
     $chunk:expr) => {{
        let a = decode_a($word);
        let left = $pin.reg($reg_base + usize::from(decode_b($word)));
        let imm = i32::from(decode_c($word));
        if let Some(value) = fast_bit_imm(Opcode::$op, left, imm) {
            $pin.set_reg($reg_base + usize::from(a), value);
        } else {
            let result =
                super::ops::bitwise_slow($vm, Opcode::$op, left, Value::from_i32(imm), $instr_pc);
            apply_op_result!($vm, $pin, result, $pc, $chunk, $reg_base, a);
        }
    }};
}

macro_rules! fused_cmp_arm {
    ($vm:expr, $pin:expr, $cmp:expr, $word:expr, $instr_pc:expr, $pc:expr, $chunk:expr,
     $base:expr, $back_edges:expr, $threshold:expr) => {{
        let left = $pin.reg($base + usize::from(decode_a($word)));
        let right = $pin.reg($base + usize::from(decode_b($word)));
        match compare_verdict($vm, $cmp, left, right, $instr_pc) {
            CompareVerdict::Bool(result) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                if !result {
                    let imm = i32::from(decode_imm8($word));
                    let target = ($pc as i32).wrapping_add(imm) as u32;
                    if imm < 0 {
                        backward_jump!(
                            $vm,
                            $pin,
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
            }
            CompareVerdict::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            CompareVerdict::Unhandled => return RunStep::Return(Value::UNDEFINED),
        }
    }};
}

macro_rules! imm_cmp_arm {
    ($cmp:expr, $vm:expr, $pin:expr, $word:expr, $instr_pc:expr, $pc:expr, $chunk:expr,
     $base:expr, $back_edges:expr, $threshold:expr) => {{
        let left = $pin.reg($base + usize::from(decode_a($word)));
        let imm = i32::from(decode_bx($word));
        // SAFETY: verify_chunk bounds both words of every fused compare and
        // the active frame pins chunk code.
        let payload = unsafe { *$pin.code.add($instr_pc as usize + 1) };
        let delta = super::sign_extend_24(payload) as i32;
        $pc = $instr_pc + 2;
        match compare_verdict($vm, $cmp, left, Value::from_i32(imm), $instr_pc) {
            CompareVerdict::Bool(result) => {
                $pin.reload_regs($vm);
                $pin.reload_cells($vm);
                if !result {
                    let target = ($pc as i32).wrapping_add(delta) as u32;
                    if delta < 0 {
                        backward_jump!(
                            $vm,
                            $pin,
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
            }
            CompareVerdict::Caught => reload_top!($vm, $pin, $pc, $chunk, $base),
            CompareVerdict::Unhandled => return RunStep::Return(Value::UNDEFINED),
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
        let mut tier_threshold = self.tier_up.threshold;
        let mut back_edges: u32 = 0;
        let Some(mut pin) = Pin::new(self, chunk_id) else {
            exception::fetch_error(self, chunk_id, pc);
            return RunStep::Return(Value::UNDEFINED);
        };

        loop {
            let instr_pc = pc;
            // SAFETY: verify_chunk bounds every jump target and instruction
            // stream inside code, reload_chunk checks a terminal Return, and
            // the active frame pins the chunk so code stays resident.
            let word = unsafe { *pin.code.add(instr_pc as usize) };
            pc = instr_pc + 1;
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
                    bit_arm!(BitAnd, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::BitOr => {
                    bit_arm!(BitOr, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::BitXor => {
                    bit_arm!(BitXor, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::Shl => {
                    bit_arm!(Shl, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::Shr => {
                    bit_arm!(Shr, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::Ushr => {
                    bit_arm!(Ushr, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::Add => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_add(left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::add_slow(self, left, right, instr_pc);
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
                        let result = super::ops::sub_slow(self, left, right, instr_pc);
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
                        let result = super::ops::mul_slow(self, left, right, instr_pc);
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
                        let result = super::ops::div_slow(self, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Mod => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    let result = mod_op(self, left, right, instr_pc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::AddIntImm => {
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
                        let result =
                            super::ops::add_slow(self, source, Value::from_i32(imm), instr_pc);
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
                        } else {
                            Value::from_i32(-value)
                        };
                        pin.set_reg(reg_base + usize::from(a), result);
                    } else if source.is_f64() {
                        let result = Value::from_f64(-source.as_f64_unchecked());
                        pin.set_reg(reg_base + usize::from(a), result);
                    } else {
                        let result = super::ops::neg_slow(self, source, instr_pc);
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
                    let result = compare_op(self, Opcode::Lt, left, right, instr_pc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Le => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    let result = compare_op(self, Opcode::Le, left, right, instr_pc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Jmp => {
                    let delta = decode_sjx(word);
                    let target = (pc as i32).wrapping_add(delta) as u32;
                    if delta < 0 {
                        backward_jump!(
                            self,
                            pin,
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
                    let value = pin.reg(reg_base + usize::from(decode_a(word)));
                    if !super::ops::to_boolean(self, value) {
                        let delta = decode_sbx(word);
                        let target = (pc as i32).wrapping_add(i32::from(delta)) as u32;
                        if delta < 0 {
                            backward_jump!(
                                self,
                                pin,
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
                    let value = pin.reg(reg_base + usize::from(decode_a(word)));
                    if super::ops::to_boolean(self, value) {
                        let delta = decode_sbx(word);
                        let target = (pc as i32).wrapping_add(i32::from(delta)) as u32;
                        if delta < 0 {
                            backward_jump!(
                                self,
                                pin,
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
                        pin,
                        Opcode::Lt,
                        word,
                        instr_pc,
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
                        pin,
                        Opcode::Le,
                        word,
                        instr_pc,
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
                        let imm = i32::from(decode_imm8(word));
                        let target = (pc as i32).wrapping_add(imm) as u32;
                        if imm < 0 {
                            backward_jump!(
                                self,
                                pin,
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
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let obj = pin.reg(reg_base + usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    if cache.aux & 0xFF == IcKind::OwnInline as u32 {
                        if let Some(id) = obj.as_object()
                            && let Some(value) = own_inline_get(&pin, cache, id)
                        {
                            pin.set_reg(reg_base + usize::from(a), value);
                            continue;
                        }
                    } else if let Some(value) = fast_get_other(self, pin.raw(), cache, obj) {
                        pin.set_reg(reg_base + usize::from(a), value);
                        continue;
                    }
                    let result =
                        super::ic::get_prop_ic(self, host, chunk_id, usize::from(c), obj, instr_pc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::SetPropIc => {
                    let a = decode_a(word);
                    let c = decode_c(word);
                    let target = pin.reg(reg_base + usize::from(a));
                    let value = pin.reg(reg_base + usize::from(decode_b(word)));
                    let cache = pin.ic_at(c);
                    if fast_set_prop(&pin, cache, target, value) {
                        continue;
                    }
                    let result = super::ic::set_prop_ic(
                        self,
                        host,
                        chunk_id,
                        usize::from(c),
                        target,
                        value,
                        instr_pc,
                    );
                    apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                }
                Opcode::GetElem => {
                    let a = decode_a(word);
                    let obj = pin.reg(reg_base + usize::from(decode_b(word)));
                    let key = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_get_elem(&pin, self, obj, key) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ic::get_elem_slow(self, host, obj, key, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::SetElem => {
                    let a = decode_a(word);
                    let target = pin.reg(reg_base + usize::from(a));
                    let key = pin.reg(reg_base + usize::from(decode_b(word)));
                    let value = pin.reg(reg_base + usize::from(decode_c(word)));
                    if fast_set_elem(&pin, self, target, key, value) != Some(true) {
                        let result =
                            super::ic::set_elem_slow(self, host, target, key, value, instr_pc);
                        apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                    }
                }
                Opcode::GetGlobalIc => {
                    let a = decode_a(word);
                    let bx = decode_bx(word);
                    let result = super::ic::get_global_ic(self, host, chunk_id, bx, instr_pc);
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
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
                                    let result = exception::upvalue_error(self, instr_pc);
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
                            let result = exception::upvalue_error(self, instr_pc);
                            apply_void_result!(self, pin, result, pc, chunk_id, reg_base);
                        }
                    }
                }
                Opcode::Call => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let callee = pin.reg(reg_base + usize::from(a));
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) =
                            super::call::push_closure_fast(self, callee_id, reg_base, a, argc, pc)
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        pin.adopt_call(self, chunk);
                        continue;
                    }
                    let result = if callee.is_object() {
                        super::call::call_known(self, host, callee, a, argc, instr_pc, pc)
                    } else {
                        super::call::call_ic(self, host, a, argc, instr_pc, pc)
                    };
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
                            instr_pc,
                            pc,
                        );
                        apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                        continue;
                    };
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) =
                            super::call::push_closure_fast(self, callee_id, reg_base, a, argc, pc)
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        pin.adopt_call(self, chunk);
                        continue;
                    }
                    pin.set_reg(reg_base + usize::from(a), callee);
                    let result = super::call::call_known(self, host, callee, a, argc, instr_pc, pc);
                    apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Construct => {
                    let a = decode_a(word);
                    let argc = decode_b(word);
                    let callee = pin.reg(reg_base + usize::from(a));
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) =
                            super::call::push_construct_fast(self, callee_id, reg_base, a, argc, pc)
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        pin.adopt(self, chunk);
                        continue;
                    }
                    let result = super::call::construct_ic(self, host, a, argc, instr_pc, pc);
                    apply_call_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::Return => {
                    let a = decode_a(word);
                    let value = pin.reg(reg_base + usize::from(a));
                    if fast_return(self, &mut pin, value, &mut pc, &mut chunk_id, &mut reg_base) {
                        continue;
                    }
                    match super::call::return_value(self, value, instr_pc) {
                        ReturnOutcome::Finished(value) => return RunStep::Return(value),
                        ReturnOutcome::Invoked(value) => return RunStep::Return(value),
                        ReturnOutcome::Resumed => {
                            reload_top!(self, pin, pc, chunk_id, reg_base);
                        }
                    }
                }
                Opcode::NewObject => {
                    let a = decode_a(word);
                    let result = super::new_object(self, decode_bx(word));
                    apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                }
                Opcode::BitAndImm => {
                    bit_imm_arm!(BitAnd, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::BitOrImm => {
                    bit_imm_arm!(BitOr, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::BitXorImm => {
                    bit_imm_arm!(BitXor, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::ShlImm => {
                    bit_imm_arm!(Shl, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::ShrImm => {
                    bit_imm_arm!(Shr, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::UshrImm => {
                    bit_imm_arm!(Ushr, self, pin, word, reg_base, instr_pc, pc, chunk_id);
                }
                Opcode::MulImm => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let imm = i32::from(decode_c(word));
                    if let Some(value) = fast_mul_imm(left, imm) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::mul_slow(self, left, Value::from_i32(imm), instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::BinaryConst => {
                    let a = decode_a(word);
                    let b = decode_b(word);
                    let sub = decode_c(word);
                    // SAFETY: verify_chunk bounds both words of every
                    // BinaryConst and the active frame pins chunk code.
                    let payload = unsafe { *pin.code.add(instr_pc as usize + 1) };
                    let constant = pin.const_at(payload as u16);
                    let operand = pin.reg(reg_base + usize::from(b));
                    let (left, right) = if sub & BINARY_CONST_LEFT != 0 {
                        (constant, operand)
                    } else {
                        (operand, constant)
                    };
                    let spec = BinaryConstOp::from_u8(sub & !BINARY_CONST_LEFT)
                        .unwrap_or(BinaryConstOp::Add);
                    pc = instr_pc + 2;
                    if let Some(value) = fast_binary_const(spec, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = binary_const_slow(self, spec, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::AddIntImmJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(reg_base + usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    // SAFETY: verify_chunk bounds both words of every fused
                    // increment and the active frame pins chunk code.
                    let payload = unsafe { *pin.code.add(instr_pc as usize + 1) };
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = instr_pc + 2;
                    let mut did_jump = true;
                    if source.is_i32() {
                        let x = source.as_i32_unchecked();
                        let value = match x.checked_add(imm) {
                            Some(sum) => Value::from_i32(sum),
                            None => Value::from_f64((i64::from(x) + i64::from(imm)) as f64),
                        };
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::add_slow(self, source, Value::from_i32(imm), instr_pc);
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
                        let target = (pc as i32).wrapping_add(delta) as u32;
                        if delta < 0 {
                            backward_jump!(
                                self,
                                pin,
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
                Opcode::LtJmpFalseImm => {
                    imm_cmp_arm!(
                        Opcode::Lt,
                        self,
                        pin,
                        word,
                        instr_pc,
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
                        pin,
                        word,
                        instr_pc,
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
                    // SAFETY: verify_chunk bounds both words of every fused
                    // compare and the active frame pins chunk code.
                    let payload = unsafe { *pin.code.add(instr_pc as usize + 1) };
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = instr_pc + 2;
                    let equal = match strict_eq_fast(left, imm) {
                        Some(equal) => equal,
                        None => super::ops::strict_eq_value(self, left, imm),
                    };
                    if !equal {
                        let target = (pc as i32).wrapping_add(delta) as u32;
                        if delta < 0 {
                            backward_jump!(
                                self,
                                pin,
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
                Opcode::Invalid => return RunStep::Return(Value::UNDEFINED),
                Opcode::Ext => {
                    let op_byte = decode_a(word);
                    // SAFETY: verify_chunk bounds both words of every Ext
                    // instruction and the active frame pins the chunk code.
                    let payload = unsafe { *pin.code.add(instr_pc as usize + 1) };
                    if op_byte == ExtOp::CheckTdz as u8 {
                        let value = pin.reg(reg_base + usize::from(decode_bx(word) as u8));
                        if !value.is_empty() {
                            pc = instr_pc + 2;
                            continue;
                        }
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
                        _ => None,
                    } {
                        pc = instr_pc + 2;
                        pin.set_reg(
                            reg_base + usize::from(decode_bx(word) as u8),
                            bool_value(result),
                        );
                        continue;
                    }
                    let outcome = cold_ops::exec_ext(self, host, instr_pc, &mut pc, word, payload);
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
