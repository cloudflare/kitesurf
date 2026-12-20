// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    ChunkBody, IcKind, InlineCache, Opcode, PrimKind, decode_a, decode_b, decode_bx, decode_c,
    decode_imm8, decode_op, decode_sbx, decode_sjx,
};
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ChunkId, ElementsId, ObjectId, Value};

use super::{
    CallFrame, CallFrameCold, CallOutcome, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GENERATOR,
    FRAME_IS_INVOKE, OpResult, ReturnOutcome, RunStep, Vm,
};

/// Pinned slices for the active frame, refreshed after any helper that can
/// resize registers, allocate cells, or change the active chunk.
#[derive(Clone, Copy)]
struct Pin {
    body: *const ChunkBody,
    code: *const u32,
    regs: *mut Value,
    cells: *mut u64,
}

impl Pin {
    #[inline]
    fn new(vm: &mut Vm, chunk: ChunkId) -> Option<Self> {
        let mut pin = Self {
            body: core::ptr::null(),
            code: core::ptr::null(),
            regs: vm.regs.as_mut_ptr(),
            cells: vm.heap.cells.as_mut_ptr() as *mut u64,
        };
        if !pin.reload_chunk(vm, chunk) {
            return None;
        }
        Some(pin)
    }

    #[inline]
    fn reload_chunk(&mut self, vm: &Vm, chunk: ChunkId) -> bool {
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
    fn reload_regs(&mut self, vm: &mut Vm) {
        self.regs = vm.regs.as_mut_ptr();
    }

    #[inline]
    fn reload_cells(&mut self, vm: &mut Vm) {
        self.cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    }

    #[inline(always)]
    fn reg(&self, index: usize) -> Value {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) }
    }

    #[inline(always)]
    fn set_reg(&self, index: usize, value: Value) {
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
    fn raw(&self) -> super::ic::RawView {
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
        ok
    }
}

#[derive(Clone, Copy)]
enum CompareVerdict {
    Bool(bool),
    Caught,
    Unhandled,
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
fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

#[inline(always)]
fn cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}

#[inline(always)]
fn own_inline_get(pin: &Pin, cache: InlineCache, id: ObjectId) -> Option<Value> {
    if cache.slot_or_pic & 0x8000_0000 != 0 {
        return None;
    }
    let slot = cache.slot_or_pic & 0x7FFF;
    let base = cell_base(id);
    let word_index = base + 4 + slot;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let shape_word = *pin.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return None;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        if slot >= ((word3 >> 24) & 0xFF) as u32 {
            return None;
        }
        Some(Value::from_bits(*pin.cells.add(word_index as usize)))
    }
}

#[inline(always)]
fn fast_transition_set(pin: &Pin, cache: InlineCache, id: ObjectId, value: Value) -> bool {
    let offset = cache.aux >> 8;
    if offset > 0xFF {
        return false;
    }
    let base = cell_base(id);
    let word_index = base + 4 + offset;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let word0 = *pin.cells.add(base as usize);
        if (word0 as u32) != cache.shape.0 {
            return false;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        if word3 & u64::from(FLAG_EXTENSIBLE) == 0 || word3 & u64::from(FLAG_IS_PROTO) != 0 {
            return false;
        }
        if offset >= ((word3 >> 24) & 0xFF) as u32 {
            return false;
        }
        let next_shape = u64::from(cache.slot_or_pic);
        *pin.cells.add(base as usize) = (word0 & 0xFFFF_FFFF_0000_0000) | next_shape;
        *pin.cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline(always)]
fn fast_set_prop(pin: &Pin, cache: InlineCache, target: Value, value: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    match cache.kind() {
        IcKind::TransitionInline => fast_transition_set(pin, cache, id, value),
        IcKind::OwnInline => fast_own_inline_set(pin, cache, id, value),
        IcKind::Polymorphic => super::ic::fast_pic_set(pin.raw(), cache, id, value),
        _ => false,
    }
}

#[inline(always)]
fn fast_own_inline_set(pin: &Pin, cache: InlineCache, id: ObjectId, value: Value) -> bool {
    if cache.slot_or_pic & 0x8000_0000 != 0 || (cache.aux >> 8) & 1 == 0 {
        return false;
    }
    let slot = cache.slot_or_pic & 0x7FFF;
    let base = cell_base(id);
    let word_index = base + 4 + slot;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let shape_word = *pin.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return false;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        if word3 & u64::from(FLAG_IS_PROTO) != 0 {
            return false;
        }
        if slot >= ((word3 >> 24) & 0xFF) as u32 {
            return false;
        }
        *pin.cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline(always)]
fn fast_get_elem(pin: &Pin, vm: &Vm, obj: Value, key: Value) -> Option<Value> {
    let id = obj.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word1, word3) = unsafe {
        (
            *pin.cells.add((base + 1) as usize),
            *pin.cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        return super::property::fast_typed_get_inline(vm, id, index);
    }
    if kind == ObjectKind::Host as u64 {
        return None;
    }
    let elements = ElementsId::from_raw(word1 as u32)?;
    let value = vm.heap.elements.get_elem(elements, index)?;
    if value.is_empty() { None } else { Some(value) }
}

#[inline(always)]
fn fast_set_elem(pin: &Pin, vm: &mut Vm, target: Value, key: Value, value: Value) -> Option<bool> {
    let id = target.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word1, word3) = unsafe {
        (
            *pin.cells.add((base + 1) as usize),
            *pin.cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::Host as u64 {
        return None;
    }
    if kind == ObjectKind::TypedArray as u64 {
        return super::property::fast_typed_set_inline(vm, id, index, value);
    }
    let elements = ElementsId::from_raw(word1 as u32)?;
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
                        0 => Value::UNDEFINED,
                        1 => Value::NULL,
                        2 => Value::FALSE,
                        3 => Value::TRUE,
                        4 => Value::EMPTY,
                        5 => pin.reg(reg_base),
                        _ => Value::UNDEFINED,
                    };
                    pin.set_reg(reg_base + usize::from(a), value);
                }
                Opcode::BitAnd
                | Opcode::BitOr
                | Opcode::BitXor
                | Opcode::Shl
                | Opcode::Shr
                | Opcode::Ushr => {
                    let a = decode_a(word);
                    let left = pin.reg(reg_base + usize::from(decode_b(word)));
                    let right = pin.reg(reg_base + usize::from(decode_c(word)));
                    if let Some(value) = fast_bit_op(op, left, right) {
                        pin.set_reg(reg_base + usize::from(a), value);
                    } else {
                        let result = super::ops::bitwise_slow(self, op, left, right, instr_pc);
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
                        let sum = i64::from(source.as_i32_unchecked()) + i64::from(imm);
                        let value = if i32::try_from(sum).is_ok() {
                            Value::from_i32(sum as i32)
                        } else {
                            Value::from_f64(sum as f64)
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
                    if cache.kind() == IcKind::OwnInline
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
                    let outcome = cold_ops::exec_ext(self, host, instr_pc, &mut pc);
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

fn fast_return(
    vm: &mut Vm,
    pin: &mut Pin,
    value: Value,
    pc: &mut u32,
    chunk_id: &mut ChunkId,
    reg_base: &mut usize,
) -> bool {
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    if vm.frames.len() < 2 {
        return false;
    }
    if frame.flags & (FRAME_IS_ENTRY | FRAME_IS_INVOKE | FRAME_IS_GENERATOR) != 0 {
        return false;
    }
    if vm.open_upvals_top >= frame.reg_base {
        return false;
    }
    if frame.has_cold() {
        let Some(cold) = vm.cold_frames.get(frame.cold_idx as usize) else {
            return false;
        };
        if cold.pending_completion.is_some() {
            return false;
        }
    }
    let mut value = value;
    if frame.has_flag(FRAME_IS_CONSTRUCT) {
        let instance = pin.reg(frame.reg_base as usize);
        if !value.is_object() {
            value = instance;
        }
    }
    let caller: CallFrame = vm.frames[vm.frames.len() - 2];
    if !pin.reload_chunk(vm, caller.chunk) {
        return false;
    }
    let top = super::call::caller_top(vm, caller);
    if let Some(entry) = vm.chunks.get_mut(frame.chunk) {
        entry.active_frames = entry.active_frames.saturating_sub(1);
    }
    if frame.has_cold() {
        let index = frame.cold_idx as usize;
        if index + 1 == vm.cold_frames.len() {
            vm.cold_frames.pop();
        } else if let Some(cold) = vm.cold_frames.get_mut(index) {
            *cold = CallFrameCold::new();
        }
    }
    vm.frames.pop();
    vm.active_frames = vm.active_frames.saturating_sub(1);
    if vm.regs.len() < top {
        vm.regs.resize(top, Value::UNDEFINED);
    } else {
        vm.regs.truncate(top);
    }
    *pc = caller.pc;
    *chunk_id = caller.chunk;
    *reg_base = caller.reg_base as usize;
    pin.reload_regs(vm);
    pin.reload_cells(vm);
    let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
    if dest < vm.regs.len() {
        pin.set_reg(dest, value);
    }
    true
}

#[inline(always)]
fn fast_add(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let sum = i64::from(left.as_i32_unchecked()) + i64::from(right.as_i32_unchecked());
        return Some(if i32::try_from(sum).is_ok() {
            Value::from_i32(sum as i32)
        } else {
            Value::from_f64(sum as f64)
        });
    }
    if left.is_number() && right.is_number() {
        let sum = left.as_f64().unwrap_or(f64::NAN) + right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(sum));
    }
    None
}

#[inline(always)]
fn fast_sub(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let diff = i64::from(left.as_i32_unchecked()) - i64::from(right.as_i32_unchecked());
        return Some(if i32::try_from(diff).is_ok() {
            Value::from_i32(diff as i32)
        } else {
            Value::from_f64(diff as f64)
        });
    }
    if left.is_number() && right.is_number() {
        let diff = left.as_f64().unwrap_or(f64::NAN) - right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(diff));
    }
    None
}

#[inline(always)]
fn fast_mul(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        return Some(mul_i32(left.as_i32_unchecked(), right.as_i32_unchecked()));
    }
    if left.is_number() && right.is_number() {
        let product = left.as_f64().unwrap_or(f64::NAN) * right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(product));
    }
    None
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

#[inline(always)]
fn number_to_i32(value: Value) -> i32 {
    if value.is_i32() {
        return value.as_i32_unchecked();
    }
    let number = value.as_f64_unchecked();
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let truncated = number.trunc();
    let modulo = truncated.rem_euclid(4_294_967_296.0);
    modulo as u32 as i32
}

#[inline(always)]
fn fast_bit_op(op: Opcode, left: Value, right: Value) -> Option<Value> {
    if !(Value::both_i32(left, right) || (left.is_number() && right.is_number())) {
        return None;
    }
    let x = number_to_i32(left);
    let y = number_to_i32(right);
    let value = match op {
        Opcode::BitAnd => x & y,
        Opcode::BitOr => x | y,
        Opcode::BitXor => x ^ y,
        Opcode::Shl => x.wrapping_shl(y as u32 & 31),
        Opcode::Shr => x.wrapping_shr(y as u32 & 31),
        Opcode::Ushr => ((x as u32) >> (y as u32 & 31)) as i32,
        _ => return None,
    };
    Some(Value::from_i32(value))
}

#[inline(always)]
fn strict_eq_fast(left: Value, right: Value) -> Option<bool> {
    if left.to_bits() == right.to_bits() {
        if left.is_f64() && left.as_f64_unchecked().is_nan() {
            return Some(false);
        }
        return Some(true);
    }
    if left.is_number() && right.is_number() {
        let a = left.as_f64().unwrap_or(f64::NAN);
        let b = right.as_f64().unwrap_or(f64::NAN);
        return Some(a == b);
    }
    None
}

const CLOSED_UPVAL_SLOT: u32 = u32::MAX;

#[inline]
fn fast_read_upval(pin: &Pin, vm: &Vm, index: usize) -> Option<Value> {
    let frame = vm.frames.last()?;
    let base = cell_base(frame.closure);
    // SAFETY: the closure ObjectId comes from alloc_object cells, which never
    // shrink; its payload word lies inside the cell.
    let payload = unsafe { *pin.cells.add((base + 2) as usize) } as u32;
    let closure = vm.heap.closures.get_raw(payload)?;
    let upval = closure.upvalues.get(index)?;
    let raw = upval.raw();
    if let Some(&slot) = vm.open_by_upval.get(raw as usize)
        && slot != CLOSED_UPVAL_SLOT
    {
        if slot as usize >= vm.regs.len() {
            return Some(Value::UNDEFINED);
        }
        return Some(pin.reg(slot as usize));
    }
    vm.heap.upvalues.get_raw(raw).map(|cell| cell.value)
}

#[inline]
fn fast_write_upval(pin: &Pin, vm: &mut Vm, index: usize, value: Value) -> bool {
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    let base = cell_base(frame.closure);
    // SAFETY: the closure ObjectId comes from alloc_object cells, which never
    // shrink; its payload word lies inside the cell.
    let payload = unsafe { *pin.cells.add((base + 2) as usize) } as u32;
    let Some(upval) = vm
        .heap
        .closures
        .get_raw(payload)
        .and_then(|closure| closure.upvalues.get(index).copied())
    else {
        return false;
    };
    let raw = upval.raw();
    if let Some(&slot) = vm.open_by_upval.get(raw as usize)
        && slot != CLOSED_UPVAL_SLOT
    {
        if (slot as usize) < vm.regs.len() {
            pin.set_reg(slot as usize, value);
        }
        return true;
    }
    if let Some(cell) = vm.heap.upvalues.get_raw_mut(raw) {
        cell.value = value;
        return true;
    }
    false
}

#[inline(always)]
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

#[inline(never)]
#[cold]
fn cold_compare(vm: &mut Vm, op: Opcode, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if op == Opcode::Lt {
        super::ops::lt_slow(vm, left, right, instr_pc)
    } else {
        super::ops::le_slow(vm, left, right, instr_pc)
    }
}

fn mod_op(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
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

fn compare_op(vm: &mut Vm, op: Opcode, left: Value, right: Value, instr_pc: u32) -> OpResult {
    match compare_fast(op, left, right) {
        Some(value) => OpResult::Value(bool_value(value)),
        None => cold_compare(vm, op, left, right, instr_pc),
    }
}

#[inline]
fn compare_verdict(
    vm: &mut Vm,
    op: Opcode,
    left: Value,
    right: Value,
    instr_pc: u32,
) -> CompareVerdict {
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
