// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    ChunkBody, ExtOp, IcKind, InlineCache, Opcode, PrimKind, decode_a, decode_b, decode_bx,
    decode_c, decode_imm8, decode_op, decode_sbx, decode_sjx,
};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::dispatch_cold::{
    CompareVerdict, compare_fast, compare_op, compare_verdict, ext_ordered_opcode,
    ext_strict_not_eq, fast_add, fast_bit_op, fast_get_elem, fast_mul, fast_read_upval,
    fast_return, fast_set_elem, fast_set_prop, fast_sub, fast_write_upval, mod_op, own_inline_get,
    strict_eq_fast,
};
use super::{CallOutcome, OpResult, ReturnOutcome, RunStep, Vm};

/// Pinned slices for the active frame, refreshed after any helper that can
/// resize registers, allocate cells, or change the active chunk.
#[derive(Clone, Copy)]
pub(super) struct Pin {
    pub(super) body: *const ChunkBody,
    code: *const u32,
    regs: *mut Value,
    pub(super) cells: *mut u64,
    pub(super) upvals: *const crate::value::UpvalId,
    pub(super) upvals_len: u32,
}

impl Pin {
    #[inline]
    fn new(vm: &mut Vm, chunk: ChunkId) -> Option<Self> {
        let mut pin = Self {
            body: core::ptr::null(),
            code: core::ptr::null(),
            regs: vm.regs.as_mut_ptr(),
            cells: vm.heap.cells.as_mut_ptr() as *mut u64,
            upvals: core::ptr::null(),
            upvals_len: 0,
        };
        if !pin.reload_chunk(vm, chunk) {
            return None;
        }
        if let Some(frame) = vm.frames.last() {
            let closure = frame.closure;
            pin.reload_closure(vm, closure);
        }
        Some(pin)
    }

    #[inline]
    pub(super) fn reload_closure(&mut self, vm: &Vm, closure: ObjectId) {
        let base = cell_base(closure);
        // SAFETY: the closure ObjectId comes from alloc_object cells, which
        // never shrink; its payload word lies inside the cell.
        let payload = unsafe { *self.cells.add((base + 2) as usize) } as u32;
        if let Some(data) = vm.heap.closures.get_raw(payload) {
            self.upvals = data.upvalues.as_ptr();
            self.upvals_len = data.upvalues.len() as u32;
        } else {
            self.upvals = core::ptr::null();
            self.upvals_len = 0;
        }
    }

    #[inline]
    pub(super) fn reload_chunk(&mut self, vm: &Vm, chunk: ChunkId) -> bool {
        let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
            return false;
        };
        let ends_in_return = body
            .code
            .last()
            .is_some_and(|word| decode_op(*word) == Opcode::Return);
        let ends_in_throw = body.code.len() >= 2 && {
            let header = body.code[body.code.len() - 2];
            decode_op(header) == Opcode::Ext
                && decode_a(header) == crate::compiler::bytecode::ExtOp::Throw as u8
        };
        if !ends_in_return && !ends_in_throw {
            return false;
        }
        self.body = body as *const ChunkBody;
        self.code = body.code.as_ptr();
        true
    }

    #[inline]
    pub(super) fn reload_regs(&mut self, vm: &mut Vm) {
        self.regs = vm.regs.as_mut_ptr();
    }

    #[inline]
    pub(super) fn reload_cells(&mut self, vm: &mut Vm) {
        self.cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    }

    #[inline(always)]
    pub(super) fn reg(&self, index: usize) -> Value {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) }
    }

    #[inline(always)]
    pub(super) fn set_reg(&self, index: usize, value: Value) {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) = value }
    }

    #[inline(always)]
    fn const_at(&self, index: u16) -> Value {
        // SAFETY: the active frame pins the chunk body, so its consts slice
        // stays resident; verify_chunk bounds every const index.
        let body = unsafe { &*self.body };
        unsafe { *body.consts.as_ptr().add(usize::from(index)) }
    }

    #[inline(always)]
    pub(super) fn raw(&self) -> super::ic::RawView {
        // SAFETY: the active frame pins the chunk body so its pics pointer
        // stays valid and current while no allocating helper runs.
        let body = unsafe { &*self.body };
        super::ic::RawView {
            cells: self.cells,
            pics: body.pics.as_ptr(),
        }
    }

    #[inline(always)]
    fn ic_at(&self, index: u8) -> InlineCache {
        // SAFETY: the active frame pins the chunk body, so its IC slice stays
        // resident; verify_chunk bounds every IC index.
        let body = unsafe { &*self.body };
        unsafe { *body.ics.as_ptr().add(usize::from(index)) }
    }

    #[inline]
    fn adopt(&mut self, vm: &mut Vm, chunk: ChunkId) {
        let _ = self.reload_chunk(vm, chunk);
        self.reload_regs(vm);
        self.reload_cells(vm);
        if let Some(frame) = vm.frames.last() {
            let closure = frame.closure;
            self.reload_closure(vm, closure);
        }
    }
}

macro_rules! reload_top {
    ($vm:expr, $pin:expr, $pc:expr, $chunk:expr, $base:expr) => {{
        let Some(frame) = $vm.frames.last().copied() else {
            return RunStep::Return(Value::UNDEFINED);
        };
        $pc = frame.pc;
        $chunk = frame.chunk;
        $base = frame.reg_base as usize;
        if !$pin.reload_chunk($vm, frame.chunk) {
            exception::fetch_error($vm, frame.chunk, frame.pc);
            return RunStep::Return(Value::UNDEFINED);
        }
        $pin.reload_regs($vm);
        $pin.reload_cells($vm);
        $pin.reload_closure($vm, frame.closure);
    }};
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
        if $vm.fuel != u64::MAX {
            $vm.fuel = $vm.fuel.saturating_sub(1);
            if $vm.fuel == 0 {
                match exception::fuel_exhausted($vm, $instr_pc) {
                    OpResult::Caught => {
                        reload_top!($vm, $pin, $pc, $chunk, $base);
                        continue;
                    }
                    _ => return RunStep::Return(Value::UNDEFINED),
                }
            }
        }
        $back_edges = $back_edges.wrapping_add(1);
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

macro_rules! fused_cmp_arm {
    ($vm:expr, $pin:expr, $cmp:expr, $word:expr, $instr_pc:expr, $pc:expr, $chunk:expr,
     $base:expr, $back_edges:expr, $threshold:expr) => {{
        let left = $pin.reg($base + usize::from(decode_a($word)));
        let right = $pin.reg($base + usize::from(decode_b($word)));
        match compare_verdict($vm, $cmp, left, right, $instr_pc) {
            CompareVerdict::Bool(true) => {}
            CompareVerdict::Bool(false) => {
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
                    let which = decode_bx(word);
                    let value = if which == 1 {
                        Value::NULL
                    } else if which == 5 {
                        pin.reg(reg_base)
                    } else if which == 0 {
                        Value::UNDEFINED
                    } else if which == 2 {
                        Value::FALSE
                    } else if which == 3 {
                        Value::TRUE
                    } else if which == 4 {
                        Value::EMPTY
                    } else {
                        Value::UNDEFINED
                    };
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::BitAnd => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(Opcode::BitAnd, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::bitwise_slow(self, Opcode::BitAnd, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::BitOr => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(Opcode::BitOr, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::bitwise_slow(self, Opcode::BitOr, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::BitXor => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(Opcode::BitXor, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::bitwise_slow(self, Opcode::BitXor, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Shl => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(Opcode::Shl, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::bitwise_slow(self, Opcode::Shl, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Shr => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(Opcode::Shr, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::bitwise_slow(self, Opcode::Shr, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
                }
                Opcode::Ushr => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(Opcode::Ushr, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result =
                            super::ops::bitwise_slow(self, Opcode::Ushr, left, right, instr_pc);
                        apply_op_result!(self, pin, result, pc, chunk_id, reg_base, a);
                    }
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
                    if cache.aux & 0xFF == IcKind::OwnInline as u32
                        && let Some(id) = obj.as_object()
                        && let Some(value) = own_inline_get(&pin, cache, id)
                    {
                        pin.set_reg(reg_base + usize::from(a), value);
                        continue;
                    }
                    if let Some(value) = super::ic::fast_get_other(self, pin.raw(), cache, obj) {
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
                    let result =
                        super::ic::get_global_ic(self, chunk_id, decode_bx(word), instr_pc);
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
                        pin.adopt(self, chunk);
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
                    pin.set_reg(reg_base + usize::from(a), callee);
                    if let Some(callee_id) = callee.as_object()
                        && let Some((chunk, new_base)) =
                            super::call::push_closure_fast(self, callee_id, reg_base, a, argc, pc)
                    {
                        chunk_id = chunk;
                        reg_base = new_base;
                        pc = 0;
                        pin.adopt(self, chunk);
                        continue;
                    }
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
