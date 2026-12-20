// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Exception handler lookup, frame unwinding, and finally completion state.

use crate::compiler::bytecode::{ChunkBody, ExceptionHandler};
use crate::error::{ErrorKind, JsError};
use crate::value::{ChunkId, Value};

use super::frame::{CallFrameCold, FRAME_HAS_COLD, PendingCompletion};
use super::{OpResult, Vm};

fn find_handler(body: &ChunkBody, instruction_pc: u32) -> Option<ExceptionHandler> {
    let mut selected: Option<ExceptionHandler> = None;
    for handler in &body.handlers {
        if instruction_pc < handler.try_start || instruction_pc >= handler.try_end {
            continue;
        }
        let better = selected.is_none_or(|current| {
            handler.try_start > current.try_start
                || (handler.try_start == current.try_start && handler.try_end < current.try_end)
        });
        if better {
            selected = Some(*handler);
        }
    }
    selected
}

fn exception_value(vm: &mut Vm) -> Value {
    if let Some(value) = vm.pending_throw.take() {
        vm.pending_error = None;
        return value;
    }
    if let Some(error) = vm.pending_error.take() {
        let id = vm.heap.strings.intern_str(&error.message);
        return Value::from_string(id);
    }
    Value::UNDEFINED
}

fn pending_completion(vm: &mut Vm) -> PendingCompletion {
    if let Some(value) = vm.pending_throw.take() {
        vm.pending_error = None;
        return PendingCompletion::Throw(value);
    }
    if let Some(error) = vm.pending_error.take() {
        return PendingCompletion::Error(error);
    }
    PendingCompletion::Throw(Value::UNDEFINED)
}

fn completion_value(vm: &mut Vm, completion: &PendingCompletion) -> Value {
    match completion {
        PendingCompletion::Throw(value) => *value,
        PendingCompletion::Error(error) => {
            let id = vm.heap.strings.intern_str(&error.message);
            Value::from_string(id)
        }
        PendingCompletion::Return(value) => *value,
    }
}

fn ensure_cold_frame(vm: &mut Vm, frame_index: usize) -> u16 {
    let frame = vm.frames[frame_index];
    if frame.has_cold() {
        return frame.cold_idx;
    }
    let index = vm.cold_frames.len() as u16;
    vm.cold_frames.push(CallFrameCold::new());
    let frame = &mut vm.frames[frame_index];
    frame.flags |= FRAME_HAS_COLD;
    frame.cold_idx = index;
    index
}

pub(crate) fn store_pending_completion(
    vm: &mut Vm,
    frame_index: usize,
    completion: PendingCompletion,
) {
    let cold_idx = ensure_cold_frame(vm, frame_index) as usize;
    if let Some(cold) = vm.cold_frames.get_mut(cold_idx) {
        cold.pending_completion = Some(completion);
    }
}

pub(crate) fn take_pending_completion(
    vm: &mut Vm,
    frame_index: usize,
) -> Option<PendingCompletion> {
    let frame = vm.frames.get(frame_index)?;
    if !frame.has_cold() {
        return None;
    }
    let cold_idx = frame.cold_idx as usize;
    vm.cold_frames
        .get_mut(cold_idx)
        .and_then(|cold| cold.pending_completion.take())
}

/// Throws an engine error at `instruction_pc` and unwinds to a handler.
pub(crate) fn raise_error(vm: &mut Vm, instruction_pc: u32, error: JsError) -> OpResult {
    vm.pending_throw = None;
    vm.pending_error = Some(error);
    propagate(vm, instruction_pc)
}

/// Throws an arbitrary JavaScript value at `instruction_pc`.
pub(crate) fn raise_throw(vm: &mut Vm, instruction_pc: u32, value: Value) -> OpResult {
    vm.pending_error = None;
    vm.pending_throw = Some(value);
    propagate(vm, instruction_pc)
}

/// Unwinds pending exception state to the nearest handler or invoke boundary.
pub(crate) fn propagate(vm: &mut Vm, instruction_pc: u32) -> OpResult {
    let mut current_pc = instruction_pc;
    loop {
        let Some(frame_index) = vm.frames.len().checked_sub(1) else {
            return OpResult::Unhandled;
        };
        let frame = vm.frames[frame_index];
        let handler = vm
            .chunks
            .get(frame.chunk)
            .and_then(|chunk| chunk.as_resident())
            .and_then(|body| find_handler(body, current_pc));
        if let Some(handler) = handler {
            if handler.is_finally {
                let completion = pending_completion(vm);
                let value = completion_value(vm, &completion);
                store_pending_completion(vm, frame_index, completion);
                bind_catch(vm, frame_index, handler.catch_reg, value);
            } else {
                let value = exception_value(vm);
                bind_catch(vm, frame_index, handler.catch_reg, value);
                vm.clear_pending();
            }
            vm.frames[frame_index].pc = handler.handler_pc;
            return OpResult::Caught;
        }
        if frame.is_invoke() {
            super::call::pop_frame_for_unwind(vm);
            return OpResult::Unhandled;
        }
        let was_entry = frame.is_entry();
        super::call::pop_frame_for_unwind(vm);
        if was_entry || vm.frames.is_empty() {
            return OpResult::Unhandled;
        }
        let caller = vm.frames[vm.frames.len() - 1];
        current_pc = caller.pc.saturating_sub(1);
    }
}

fn bind_catch(vm: &mut Vm, frame_index: usize, catch_reg: u8, value: Value) {
    let frame = vm.frames[frame_index];
    let index = frame.reg_base as usize + catch_reg as usize;
    if index < vm.regs.len() {
        vm.regs[index] = value;
    }
}

/// Converts an uncaught thrown value into a reportable error.
pub(crate) fn thrown_to_error(vm: &mut Vm, value: Value) -> JsError {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return JsError::new(ErrorKind::Error, text);
    }
    JsError::new(ErrorKind::Error, format!("uncaught exception: {value:?}"))
}

pub(crate) fn throw_from_finally(vm: &mut Vm, instr_pc: u32, value: Value) -> OpResult {
    if value.is_undefined()
        && let Some(frame_index) = vm.frames.len().checked_sub(1)
        && let Some(completion) = take_pending_completion(vm, frame_index)
    {
        match completion {
            PendingCompletion::Throw(previous) => {
                return raise_throw(vm, instr_pc, previous);
            }
            PendingCompletion::Error(error) => {
                return raise_error(vm, instr_pc, error);
            }
            PendingCompletion::Return(_) => {}
        }
    }
    raise_throw(vm, instr_pc, value)
}

pub(crate) fn fetch_error(vm: &mut Vm, chunk: ChunkId, _instr_pc: u32) {
    let resident = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some();
    let message = if resident {
        "instruction pointer out of bounds"
    } else {
        "chunk is not resident"
    };
    vm.pending_throw = None;
    vm.pending_error = Some(JsError::new(ErrorKind::InternalError, message));
}

pub(crate) fn upvalue_error(vm: &mut Vm, instr_pc: u32) -> OpResult {
    raise_error(
        vm,
        instr_pc,
        JsError::new(ErrorKind::InternalError, "upvalue index out of range"),
    )
}

pub(crate) fn fuel_exhausted(vm: &mut Vm, instr_pc: u32) -> OpResult {
    raise_error(
        vm,
        instr_pc,
        JsError::new(ErrorKind::InternalError, "execution fuel exhausted"),
    )
}

/// Pops the cold side-table entry belonging to a returning frame.
pub(crate) fn pop_cold_frame(vm: &mut Vm, frame_index: usize, has_cold: bool, cold_idx: u16) {
    if !has_cold {
        return;
    }
    let index = cold_idx as usize;
    if index + 1 == vm.cold_frames.len() {
        vm.cold_frames.pop();
    } else if let Some(cold) = vm.cold_frames.get_mut(index) {
        *cold = CallFrameCold::new();
    }
    let _ = frame_index;
}
