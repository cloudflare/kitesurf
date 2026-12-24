// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions. Many never wait, and those run like any other function: only an `await`
//! makes a record for the registers, and the promise is created when somebody can get it.

use super::resume::{close_captured, reopen_captured};
use super::*;
use crate::builtins::promise::{
    new_promise, reject_promise, resolve_intrinsic, resolve_promise, wait_for,
};
use crate::builtins::with_roots;
use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::heap::Reaction;
use crate::vm::call::{
    ERR_MAX_STACK, pop_frame_cleanup, pop_frame_for_unwind, push_generator, push_invoke_frame,
    push_suspended,
};
use crate::vm::cold_ops::error_outcome;
use crate::vm::exception::raise_throw;
use crate::vm::frame::FRAME_IS_ASYNC;
use crate::vm::{NativeCallGuard, VmRunGuard, caught_value};

/// What a record has in front of the registers: the closure, where it continues, and the
/// number of arguments together with the register that gets the awaited value.
const POSITION: usize = 3;

/// A function that has waited at least once. The record is a generator object that no page
/// code ever sees, and the promise is the one that the caller of the function got.
#[derive(Clone, Copy)]
struct Task {
    record: ObjectId,
    promise: ObjectId,
}

/// How a function used its turn. An error that is not a thrown value has already become
/// the error object that a `catch` in the function would have seen.
enum Turn {
    Wait(Task, Value),
    Return(Value),
    Throw(Value),
}

/// The `await` that a frame stopped at. The instruction names the registers, so the frame
/// does not have to remember them.
struct Waiting {
    source: usize,
    dest: u8,
    in_use: usize,
}

fn stack_error() -> JsError {
    JsError::new(ErrorKind::RangeError, ERR_MAX_STACK)
}

fn waiting_at(vm: &mut Vm, frame: CallFrame) -> Option<Waiting> {
    let end = frame.pc() as usize;
    let body = vm.chunk_body(frame.chunk()).ok()?;
    let &[word, payload] = body.code.get(end.checked_sub(2)?..end)? else {
        return None;
    };
    if decode_op(word) != Opcode::Ext || decode_a(word) != ExtOp::Await as u8 {
        return None;
    }
    Some(Waiting {
        source: usize::from(payload as u8),
        dest: decode_bx(word) as u8,
        in_use: match (payload >> 8) as u8 {
            0 => usize::from(body.max_regs),
            count => usize::from(count),
        },
    })
}

/// Returns whether the running function is an async one that can wait here. The same `await`
/// can run outside of one, where there is nobody to come back to.
pub(crate) fn is_async_fn_frame(vm: &Vm) -> bool {
    let frame = vm.frames.last();
    frame.is_some_and(|frame| frame.has_flag(FRAME_IS_ASYNC))
}

/// Runs an `await`. Looking at the operand can throw, which a `catch` around the `await` has
/// to see, so that comes first. The frame then stays where it is, as only `run` can put it away.
#[inline(never)]
pub(crate) fn await_in_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    source_reg: u8,
    dest_reg: u8,
    in_use: u8,
    instr_pc: u32,
) -> ExtOutcome {
    let source = base + usize::from(source_reg);
    let value = vm.regs.get(source).copied().unwrap_or_default();
    let plain = value
        .as_object()
        .is_some_and(|id| crate::builtins::promise::is_plain_promise(vm, id));
    if value.is_object() && !plain {
        vm.root_temp(value);
        let promise = match resolve_intrinsic(vm, host, value) {
            Ok(promise) => promise,
            Err(error) => return error_outcome(vm, instr_pc, error),
        };
        if let Some(slot) = vm.regs.get_mut(source) {
            *slot = promise;
        }
    }
    if let Some(frame) = vm.frames.last_mut() {
        frame.set_pc(instr_pc + 2);
    }
    vm.await_suspend =
        (1 << 24) | (u32::from(in_use) << 16) | (u32::from(dest_reg) << 8) | u32::from(source_reg);
    ExtOutcome::Unhandled
}

/// Takes the error that ended the loop. A frame whose code could not be loaded is still
/// there then, and nothing else would remove it.
fn failure(vm: &mut Vm, callers: usize) -> Turn {
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
    let thrown = vm.pending_throw.take();
    if let Some(error) = vm.pending_error.take() {
        return Turn::Throw(caught_value(vm, &error));
    }
    vm.clear_pending_thrown();
    Turn::Throw(thrown.unwrap_or_default())
}

/// Runs the top frame until the function ends or waits. `callers` is the number of frames
/// below it, so one more than that afterwards means that it waits.
fn run(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callers: usize, task: Option<Task>) -> Turn {
    let value = loop {
        if let RunStep::Return(value) = vm.run_bytecode(host) {
            break value;
        }
    };
    let packed = core::mem::replace(&mut vm.await_suspend, 0);
    if vm.pending_error.is_some() || vm.pending_throw.is_some() {
        return failure(vm, callers);
    }
    if vm.frames.len() <= callers {
        return Turn::Return(value);
    }
    let Some(frame) = vm.frames.last().copied() else {
        return failure(vm, callers);
    };
    let waiting = if packed != 0 && ((packed >> 16) as u8) != 0 {
        Some(Waiting {
            source: usize::from(packed as u8),
            dest: (packed >> 8) as u8,
            in_use: usize::from((packed >> 16) as u8),
        })
    } else {
        waiting_at(vm, frame)
    };
    match waiting {
        Some(waiting) => park(vm, frame, &waiting, task),
        None => failure(vm, callers),
    }
}

/// Moves the registers of a waiting function to its record and removes the frame. Registers
/// that the instruction does not list hold leftovers, which must not stay alive that long.
fn park(vm: &mut Vm, frame: CallFrame, waiting: &Waiting, task: Option<Task>) -> Turn {
    let base = frame.reg_base() as usize;
    let source = vm.regs.get_mut(base + waiting.source);
    let operand = source.map(core::mem::take).unwrap_or_default();
    vm.root_temp(operand);
    // Creating the record can collect garbage. The frame still has all registers then, and once
    // it is gone nothing here allocates an object.
    let task = task.unwrap_or_else(|| {
        let promise = new_promise(vm);
        vm.root_temp(Value::from_object(promise));
        let index = vm.heap.generators.alloc_raw(GeneratorData::default());
        let mut header = ObjHeader::new(ObjectKind::Generator);
        header.payload = u64::from(index);
        let record = vm.rooted_alloc_object(SlabClass::Class0, header);
        vm.root_temp(Value::from_object(record));
        Task { record, promise }
    });
    let index = vm.heap.kind_payload_of(task.record).1;
    let end = (base + waiting.in_use).min(frame.reg_end() as usize);
    let captures = vm.open_upvals_top > frame.reg_base();
    vm.heap.generators.note_write(index);
    let registers = &mut vm.regs[base..end];
    // Later waits often need a few registers more than earlier ones.
    // The spare room saves most of them from moving the list again.
    let needed = (POSITION + registers.len()).next_multiple_of(4);
    vm.heap.generators.mutate_bytes(index, |data| {
        let before_cap = data.saved.capacity();
        data.state = GeneratorState::SuspendedYield;
        data.saved.clear();
        if before_cap < needed {
            data.saved.reserve_exact(needed);
        }
        data.saved.extend([
            Value::from_object(frame.closure()),
            Value::from_i32(frame.pc() as i32),
            Value::from_i32((i32::from(frame.argc()) << 8) | i32::from(waiting.dest)),
        ]);
        data.saved.extend_from_slice(registers);
        let after_cap = data.saved.capacity();
        let delta = (after_cap != before_cap).then_some((
            before_cap * size_of::<Value>(),
            after_cap * size_of::<Value>(),
        ));
        ((), delta)
    });
    if captures {
        close_captured(vm, index, POSITION, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
    Turn::Wait(task, operand)
}

/// Makes a waiting function the top frame again and returns the register for the awaited
/// value. The record keeps its list, since most functions that wait do so more than once.
#[cold]
#[inline(never)]
fn unpark_push_slow(vm: &mut Vm, closure: ObjectId, place: Place) -> Result<CallFrame, JsError> {
    let header = vm.heap.header(closure);
    let chunk = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk);
    if let Some(chunk) = chunk {
        vm.ensure_resident(chunk)?;
    }
    push_suspended(vm, closure, place).ok_or_else(|| internal_error("chunk is not resident"))
}

fn unpark(vm: &mut Vm, record: ObjectId) -> Result<usize, JsError> {
    if vm.parked_gen.is_some() {
        crate::vm::iter::spill_parked(vm);
    }
    let index = vm.heap.kind_payload_of(record).1;
    let data = vm.heap.generators.get_raw(index);
    let position = data.and_then(|data| match *data.saved.as_slice() {
        [closure, pc, rest, ..] => Some((closure.as_object()?, pc.as_i32()?, rest.as_i32()?)),
        _ => None,
    });
    let Some((closure, pc, rest)) = position else {
        return Err(internal_error("async function is not waiting"));
    };
    let base = vm.register_top();
    let place = Place {
        pc: pc as u32,
        flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | FRAME_IS_ASYNC,
        ..Place::new(base, (rest >> 8) as usize)
    };
    let frame = match push_generator(vm, closure, place) {
        Some(frame) => frame,
        None => unpark_push_slow(vm, closure, place)?,
    };
    let mut captures = false;
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(index, Value::UNDEFINED)
    {
        let registers = &mut vm.regs[base..frame.reg_end() as usize];
        let saved = data.saved.get(POSITION..).unwrap_or_default();
        let count = saved.len().min(registers.len());
        for (dst, &src) in registers[..count].iter_mut().zip(&saved[..count]) {
            *dst = src;
        }
        for slot in &mut registers[count..] {
            *slot = Value::UNDEFINED;
        }
        data.saved.clear();
        data.state = GeneratorState::Executing;
        captures = data.has_upvalues();
    }
    if captures {
        reopen_captured(vm, index, base);
    }
    Ok(base + usize::from(rest as u8))
}

/// Settles the promise of a function that has ended, or subscribes one that waits. The caller
/// has opened a root frame that holds `task`, and gets the promise.
fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, task: Option<Task>, turn: Turn) -> ObjectId {
    let outcome = match turn {
        Turn::Wait(Task { record, promise }, operand) => {
            let reaction = Reaction::Await {
                frame: record,
                promise,
            };
            wait_for(vm, host, operand, reaction);
            return promise;
        }
        Turn::Return(value) => Ok(value),
        Turn::Throw(reason) => Err(reason),
    };
    let (Ok(value) | Err(value)) = outcome;
    vm.root_temp(value);
    let promise = match task {
        Some(Task { record, promise }) => {
            // Free what the record holds now, before the next collection counts it as in use.
            let index = vm.heap.kind_payload_of(record).1;
            if let Some(mut data) = vm.heap.generators.get_raw_mut(index) {
                *data = GeneratorData {
                    state: GeneratorState::Completed,
                    ..GeneratorData::default()
                };
            }
            promise
        }
        None => new_promise(vm),
    };
    vm.root_temp(Value::from_object(promise));
    match outcome {
        Ok(value) => resolve_promise(vm, host, promise, value),
        Err(reason) => reject_promise(vm, host, promise, reason),
    }
    promise
}

#[inline(always)]
fn resume_async_fn_turn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    task: Option<Task>,
    outcome: Result<Value, Value>,
) -> Turn {
    let callers = vm.frames.len();
    let dest = match unpark(vm, record) {
        Ok(dest) => dest,
        Err(error) => return Turn::Throw(caught_value(vm, &error)),
    };
    match outcome {
        Ok(value) => vm.regs[dest] = value,
        Err(reason) => {
            let after = vm.frames.last().map_or(0, |frame| frame.pc());
            let thrown = raise_throw(vm, after.saturating_sub(2), reason);
            if matches!(thrown, OpResult::Unhandled) {
                return failure(vm, callers);
            }
        }
    }
    run(vm, host, callers, task)
}

/// Continues a function whose awaited promise settled. The job that calls this has opened
/// a root frame that holds everything in its reaction.
#[inline(never)]
pub(crate) fn resume_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    promise: ObjectId,
    outcome: Result<Value, Value>,
    guarded: bool,
) {
    let task = Some(Task { record, promise });
    if guarded {
        if vm.frames.len() >= crate::vm::frame::MAX_CALL_DEPTH {
            let reason = caught_value(vm, &stack_error());
            finish(vm, host, task, Turn::Throw(reason));
            return;
        }
        let turn = resume_async_fn_turn(vm, host, record, task, outcome);
        finish(vm, host, task, turn);
        return;
    }
    let Some(guard) = NativeCallGuard::enter(vm) else {
        let reason = caught_value(vm, &stack_error());
        finish(vm, host, task, Turn::Throw(reason));
        return;
    };
    let vm = &mut *guard.vm;
    let turn = VmRunGuard::run(vm, |vm| {
        resume_async_fn_turn(vm, host, record, task, outcome)
    });
    finish(vm, host, task, turn);
}

/// Calls an async function: runs it to its first `await` and returns its promise.
/// Only running out of stack fails here, since every other error rejects the promise.
pub(crate) fn call_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(guard) = NativeCallGuard::enter(vm) else {
        return Err(stack_error());
    };
    let vm = &mut *guard.vm;
    let data = vm.heap.closures.get_raw(vm.heap.kind_payload_of(closure).1);
    let Some(chunk) = data.and_then(|data| data.chunk) else {
        return Err(internal_error("closure has no chunk"));
    };
    with_roots(vm, |vm| {
        let turn = VmRunGuard::run(vm, |vm| -> Result<Turn, JsError> {
            let callers = vm.frames.len();
            push_invoke_frame(vm, closure, chunk, this, args)?;
            vm.clear_leftovers(args.len());
            if let Some(frame) = vm.frames.last_mut() {
                frame.add_flags(FRAME_IS_ASYNC);
            }
            Ok(run(vm, host, callers, None))
        })?;
        Ok(Value::from_object(finish(vm, host, None, turn)))
    })
}
