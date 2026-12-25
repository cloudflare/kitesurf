// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions. Many never wait, and those run like any other function: only an `await`
//! makes a record for the registers, and the promise is created when somebody can get it.

use super::resume::{close_captured, reopen_captured};
use super::*;
use crate::builtins::promise::{
    new_promise, new_resolved_promise, reject_promise, resolve_intrinsic, resolve_promise, wait_for,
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
use crate::vm::frame::{FRAME_IS_ASYNC, FRAME_IS_INVOKE, PendingCompletion};
use crate::vm::{NativeCallGuard, VmRunGuard, caught_value};

pub(super) const FOR_AWAIT_SUSPEND: u32 = 1 << 25;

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
    ForAwait(Task, ObjectId),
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
        let promise = match with_roots(vm, |vm| {
            vm.root_temp(value);
            resolve_intrinsic(vm, host, value)
        }) {
            Ok(promise) => promise,
            Err(error) => return error_outcome(vm, instr_pc, error),
        };
        if let Some(slot) = vm.regs.get_mut(source) {
            *slot = promise;
        }
    }
    if let Some(frame) = vm.frames.last_mut() {
        frame.set_pc(instr_pc + 2);
        if !frame.has_flag(FRAME_IS_INVOKE) {
            let frame = *frame;
            let in_use_count = if in_use != 0 {
                usize::from(in_use)
            } else {
                vm.chunk_body(frame.chunk())
                    .map_or(0, |body| usize::from(body.max_regs))
            };
            return park_inline_async(
                vm,
                host,
                frame,
                &Waiting {
                    source: usize::from(source_reg),
                    dest: dest_reg,
                    in_use: in_use_count,
                },
            );
        }
    }
    vm.await_suspend =
        (1 << 24) | (u32::from(in_use) << 16) | (u32::from(dest_reg) << 8) | u32::from(source_reg);
    ExtOutcome::Unhandled
}

#[inline(always)]
fn try_handoff_to_await(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ret_dst: u16,
    value: Value,
) -> Option<crate::vm::ReturnOutcome> {
    if ret_dst == crate::vm::frame::NO_RESULT {
        return None;
    }
    let caller = vm.frames.last().copied()?;
    const MASK: u16 = FRAME_IS_ASYNC | FRAME_IS_GENERATOR | crate::vm::frame::FRAME_HAS_PARKED;
    if caller.flags() & MASK != FRAME_IS_ASYNC {
        return None;
    }
    let plain_value = !value.is_object()
        || value.as_object().is_some_and(|id| {
            vm.heap.kind_of(id) != ObjectKind::Promise
                && crate::vm::lookup_data(vm, id, vm.atom_then)
                    .is_some_and(|then| !then.is_object())
        });
    if !plain_value || !crate::builtins::promise::protocol_is_intact(vm) {
        return None;
    }
    let pc = caller.pc() as usize;
    let body = vm
        .chunks
        .get(caller.chunk())
        .and_then(|chunk| chunk.as_resident())?;
    let max_regs = usize::from(body.max_regs);
    let Some(&[word, payload]) = body.code.get(pc..pc + 2) else {
        return None;
    };
    let source_reg = payload as u8;
    if decode_op(word) != Opcode::Ext
        || decode_a(word) != ExtOp::Await as u8
        || u16::from(source_reg) != ret_dst
    {
        return None;
    }
    let dst = caller.reg_base() as usize + usize::from(ret_dst);
    let slot = vm.regs.get_mut(dst)?;
    *slot = value;
    if let Some(top) = vm.frames.last_mut() {
        top.set_pc(pc as u32 + 2);
    }
    let dest_reg = decode_bx(word) as u8;
    let in_use = (payload >> 8) as u8;
    if caller.has_flag(FRAME_IS_INVOKE) {
        vm.await_suspend = (1 << 24)
            | (u32::from(in_use) << 16)
            | (u32::from(dest_reg) << 8)
            | u32::from(source_reg);
        return Some(crate::vm::ReturnOutcome::Invoked(Value::UNDEFINED));
    }
    let mut updated = caller;
    updated.set_pc(pc as u32 + 2);
    let waiting = Waiting {
        source: usize::from(source_reg),
        dest: dest_reg,
        in_use: if in_use != 0 {
            usize::from(in_use)
        } else {
            max_regs
        },
    };
    park_inline_async(vm, host, updated, &waiting);
    Some(crate::vm::ReturnOutcome::Resumed)
}

#[inline(never)]
pub(crate) fn finish_inline_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut value: Value,
) -> Option<crate::vm::ReturnOutcome> {
    let frame_index = vm.frames.len().checked_sub(1)?;
    let frame = vm.frames[frame_index];
    if frame.flags() & (FRAME_IS_ASYNC | FRAME_IS_INVOKE) != FRAME_IS_ASYNC {
        return None;
    }
    if frame.has_cold()
        && let Some(PendingCompletion::Return(returned)) =
            crate::vm::exception::take_pending_completion(vm, frame_index)
    {
        value = returned;
    }
    if vm.open_upvals_top > frame.reg_base() {
        crate::vm::upvalue::close_upvalues(vm, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
    if let Some(outcome) = try_handoff_to_await(vm, host, frame.ret_dst(), value) {
        return Some(outcome);
    }
    let promise = new_resolved_promise(vm, host, value);
    if let Some(caller) = vm.frames.last()
        && frame.ret_dst() != crate::vm::frame::NO_RESULT
    {
        let dst = caller.reg_base() as usize + usize::from(frame.ret_dst());
        if dst < vm.regs.len() {
            vm.regs[dst] = Value::from_object(promise);
        }
    }
    Some(crate::vm::ReturnOutcome::Resumed)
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
    if packed & FOR_AWAIT_SUSPEND != 0 {
        let iter_reg = usize::from(packed as u8);
        let reg = ((packed >> 8) & 0xFFFF) as u16;
        return park_for_await(vm, frame, iter_reg, reg, task);
    }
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

#[inline(never)]
fn alloc_task(vm: &mut Vm) -> Task {
    let promise = new_promise(vm);
    vm.root_temp(Value::from_object(promise));
    let index = vm.heap.generators.alloc_raw(GeneratorData::default());
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.payload = u64::from(index);
    let record = vm.rooted_alloc_object(SlabClass::Class0, header);
    vm.root_temp(Value::from_object(record));
    Task { record, promise }
}

#[inline(never)]
fn park_inline_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    waiting: &Waiting,
) -> ExtOutcome {
    let ret_dst = frame.ret_dst();
    let Ok(promise) = with_roots(vm, |vm| {
        let Turn::Wait(Task { record, promise }, operand) = park(vm, frame, waiting, None) else {
            unreachable!();
        };
        wait_for(
            vm,
            host,
            operand,
            Reaction::Await {
                frame: record,
                promise,
            },
        );
        Ok(promise)
    }) else {
        unreachable!();
    };
    if let Some(caller) = vm.frames.last()
        && ret_dst != crate::vm::frame::NO_RESULT
    {
        let dst = caller.reg_base() as usize + usize::from(ret_dst);
        if let Some(slot) = vm.regs.get_mut(dst) {
            *slot = Value::from_object(promise);
        }
    }
    ExtOutcome::Caught
}

#[inline(never)]
pub(super) fn park_for_await_inline(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    iter_reg: usize,
    reg: u16,
) -> ExtOutcome {
    let ret_dst = frame.ret_dst();
    let Ok(promise) = with_roots(vm, |vm| {
        let Turn::ForAwait(Task { record, promise }, inner) =
            park_for_await(vm, frame, iter_reg, reg, None)
        else {
            unreachable!();
        };
        super::async_gen::step_for_await(
            vm,
            host,
            inner,
            Reaction::Await {
                frame: record,
                promise,
            },
            false,
        );
        Ok(promise)
    }) else {
        unreachable!();
    };
    if let Some(caller) = vm.frames.last()
        && ret_dst != crate::vm::frame::NO_RESULT
    {
        let dst = caller.reg_base() as usize + usize::from(ret_dst);
        if let Some(slot) = vm.regs.get_mut(dst) {
            *slot = Value::from_object(promise);
        }
    }
    ExtOutcome::Caught
}

/// Moves the registers of a waiting function to its record and removes the frame. Registers
/// that the instruction does not list hold leftovers, which must not stay alive that long.
#[inline(always)]
fn park(vm: &mut Vm, frame: CallFrame, waiting: &Waiting, task: Option<Task>) -> Turn {
    let base = frame.reg_base() as usize;
    let source = vm.regs.get_mut(base + waiting.source);
    let operand = source.map(core::mem::take).unwrap_or_default();
    vm.root_temp(operand);
    // Creating the record can collect garbage. The frame still has all registers then, and once
    // it is gone nothing here allocates an object.
    let task = task.unwrap_or_else(|| alloc_task(vm));
    let index = vm.heap.kind_payload_of(task.record).1;
    let end = (base + waiting.in_use).min(frame.reg_end() as usize);
    let captures = vm.open_upvals_top > frame.reg_base();
    vm.heap.generators.note_write(index);
    let registers = &mut vm.regs[base..end];
    // Later waits often need a few registers more than earlier ones.
    // The spare room saves most of them from moving the list again.
    let needed = registers.len().next_multiple_of(4);
    vm.heap.generators.mutate_bytes(index, |data| {
        let before_cap = data.saved.capacity();
        data.state = GeneratorState::SuspendedYield;
        data.closure = Some(frame.closure());
        data.pc = frame.pc();
        data.argc = frame.argc();
        data.reg = u16::from(waiting.dest);
        data.saved.clear();
        if before_cap < needed {
            data.saved.reserve_exact(needed);
        }
        data.saved.extend_from_slice(registers);
        let after_cap = data.saved.capacity();
        let delta = (after_cap != before_cap).then_some((
            before_cap * size_of::<Value>(),
            after_cap * size_of::<Value>(),
        ));
        ((), delta)
    });
    if captures {
        close_captured(vm, index, 0, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
    Turn::Wait(task, operand)
}

/// Parks an async function at a `for await` step while its inner generator advances.
/// The iterator register stays in place so an early exit can still call its return method.
fn park_for_await(
    vm: &mut Vm,
    frame: CallFrame,
    iter_reg: usize,
    reg: u16,
    task: Option<Task>,
) -> Turn {
    let base = frame.reg_base() as usize;
    let inner = vm.regs.get(base + iter_reg).copied().unwrap_or_default();
    let Some(inner_id) = inner.as_object() else {
        return failure(vm, vm.frames.len().saturating_sub(1));
    };
    vm.root_temp(inner);
    // Creating the record can collect garbage. The frame still has all registers then, and once
    // it is gone nothing here allocates an object.
    let task = task.unwrap_or_else(|| alloc_task(vm));
    let index = vm.heap.kind_payload_of(task.record).1;
    let end = (frame.reg_end() as usize).min(vm.regs.len());
    let captures = vm.open_upvals_top > frame.reg_base();
    vm.heap.generators.note_write(index);
    let registers = &mut vm.regs[base..end];
    let needed = registers.len();
    vm.heap.generators.mutate_bytes(index, |data| {
        let before_cap = data.saved.capacity();
        data.state = GeneratorState::SuspendedYield;
        data.closure = Some(frame.closure());
        data.pc = frame.pc();
        data.argc = frame.argc();
        data.reg = reg;
        data.saved.clear();
        if before_cap < needed {
            data.saved.reserve_exact(needed);
        }
        data.saved.extend_from_slice(registers);
        let after_cap = data.saved.capacity();
        let delta = (after_cap != before_cap).then_some((
            before_cap * size_of::<Value>(),
            after_cap * size_of::<Value>(),
        ));
        ((), delta)
    });
    if captures {
        close_captured(vm, index, 0, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
    Turn::ForAwait(task, inner_id)
}

/// Makes a waiting function the top frame again and returns the register for the awaited
/// value. The record keeps its list, since most functions that wait do so more than once.
#[cold]
#[inline(never)]
fn unpark_push_slow(vm: &mut Vm, closure: ObjectId, place: Place) -> Result<CallFrame, JsError> {
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, closure);
    if let Some(chunk) = chunk {
        vm.ensure_resident(chunk)?;
    }
    push_suspended(vm, closure, place).ok_or_else(|| internal_error("chunk is not resident"))
}

fn unpark(vm: &mut Vm, record: ObjectId) -> Result<(usize, u16), JsError> {
    if vm.parked_gen.is_some() {
        crate::vm::iter::spill_parked(vm);
    }
    let index = vm.heap.kind_payload_of(record).1;
    let data = vm.heap.generators.get_raw(index);
    let position = data
        .filter(|data| data.state == GeneratorState::SuspendedYield)
        .and_then(|data| Some((data.closure?, data.pc, data.argc, data.reg)));
    let Some((closure, pc, argc, dest)) = position else {
        return Err(internal_error("async function is not waiting"));
    };
    let base = vm.register_top();
    let place = Place {
        pc,
        flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | FRAME_IS_ASYNC,
        ..Place::new(base, usize::from(argc))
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
        let count = data.saved.len().min(registers.len());
        registers[..count].copy_from_slice(&data.saved[..count]);
        registers[count..].fill(Value::UNDEFINED);
        data.saved.clear();
        data.state = GeneratorState::Executing;
        captures = data.has_upvalues();
    }
    if captures {
        reopen_captured(vm, index, base);
    }
    Ok((base, dest))
}

/// Settles the promise of a function that has ended, or subscribes one that waits. The caller
/// has opened a root frame that holds `task`, and gets the promise.
fn finish(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    task: Option<Task>,
    turn: Turn,
    guarded: bool,
) -> ObjectId {
    let outcome = match turn {
        Turn::Wait(Task { record, promise }, operand) => {
            let reaction = Reaction::Await {
                frame: record,
                promise,
            };
            wait_for(vm, host, operand, reaction);
            return promise;
        }
        Turn::ForAwait(Task { record, promise }, inner) => {
            super::async_gen::step_for_await(
                vm,
                host,
                inner,
                Reaction::Await {
                    frame: record,
                    promise,
                },
                guarded,
            );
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
    let (base, reg) = match unpark(vm, record) {
        Ok(dest) => dest,
        Err(error) => return Turn::Throw(caught_value(vm, &error)),
    };
    match outcome {
        Ok(value) => {
            if value.is_empty() {
                vm.regs[base + usize::from(reg >> 8)] = Value::TRUE;
            } else {
                vm.regs[base + usize::from(reg as u8)] = value;
            }
        }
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
            finish(vm, host, task, Turn::Throw(reason), true);
            return;
        }
        let turn = resume_async_fn_turn(vm, host, record, task, outcome);
        finish(vm, host, task, turn, true);
        return;
    }
    let Some(guard) = NativeCallGuard::enter(vm) else {
        let reason = caught_value(vm, &stack_error());
        finish(vm, host, task, Turn::Throw(reason), false);
        return;
    };
    let vm = &mut *guard.vm;
    let turn = VmRunGuard::run(vm, |vm| {
        resume_async_fn_turn(vm, host, record, task, outcome)
    });
    finish(vm, host, task, turn, false);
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
    let Some(chunk) = crate::vm::upvalue::closure_chunk_of_id(vm, closure) else {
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
        Ok(Value::from_object(finish(vm, host, None, turn, false)))
    })
}

#[cfg(test)]
mod tests {
    use crate::{DefaultHost, Engine};

    fn run_async(body: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        let script = format!(
            "var __res = 'pending'; \
             (async () => {{ {body} }})().then(\
                v => {{ __res = String(v); }}, \
                e => {{ __res = 'ERR:' + e; }}\
              ); 0"
        );
        assert_eq!(engine.eval_script(&script).expect("start"), "0", "{body}");
        engine.eval_script("__res").expect("result")
    }

    #[test]
    fn inline_async_handoff_matches_v8_semantics() {
        let cases = [
            (
                r#"
var log = [];
async function leaf(x) { return x; }
async function worker(tag) {
  for (let i = 0; i < 3; i++) {
    log.push(tag + i);
    await leaf(tag + "1");
    await leaf({ v: tag + "2" });
  }
  return tag;
}
return Promise.all([worker("A"), worker("B")]).then(() => log.join(","));
"#,
                "A0,B0,A1,B1,A2,B2",
            ),
            (
                r#"
var tlog = [];
async function thenable() {
  return { then(resolve) { tlog.push("then"); resolve(42); } };
}
async function badThen() { return { get then() { throw new Error("boom"); } }; }
async function rejected() { return Promise.reject("rej"); }
async function pending() {
  return new Promise(r => queueMicrotask(() => r("pend")));
}
const nullProtoP = Object.setPrototypeOf(Promise.resolve(99), null);
async function nullProto() { return nullProtoP; }
const out = [];
out.push(await thenable());
out.push(tlog.join());
try { await badThen(); } catch (e) { out.push(e.message); }
try { await rejected(); } catch (e) { out.push(e); }
out.push(await pending());
out.push(Object.getPrototypeOf(await nullProto()) === null);
return out.join("|");
"#,
                "42|then|boom|rej|pend|true",
            ),
            (
                r#"
await 0;
async function leaf(v) { return v; }
var ctorGets = 0, thenCalls = 0;
const desc = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
const origThen = Promise.prototype.then;
Object.defineProperty(Promise.prototype, "constructor", {
  get() { ctorGets++; return Promise; },
  configurable: true
});
Promise.prototype.then = function (a, b) {
  thenCalls++;
  return origThen.call(this, a, b);
};
let v;
try {
  v = await leaf(7);
  if (thenCalls !== 0) throw new Error("then called " + thenCalls);
} finally {
  Object.defineProperty(Promise.prototype, "constructor", desc);
  Promise.prototype.then = origThen;
}
return v + "," + ctorGets;
"#,
                "7,1",
            ),
            (
                r#"
var flog = [];
async function leaf(v) { return v; }
async function withFinally() {
  try {
    flog.push("try");
    return await leaf("ret");
  } finally {
    flog.push("fin:" + await leaf("done"));
  }
}
async function* agen() { yield await leaf(11); yield await leaf(22); }
const a = await withFinally();
const p = leaf(5);
const isPromise = p instanceof Promise;
const b = await p;
const ag = [];
for await (const v of agen()) ag.push(v);
return [a, flog.join(","), isPromise, b, ag.join(",")].join("|");
"#,
                "ret|try,fin:done|true|5|11,22",
            ),
            (
                r#"
async function leaf(v) { return v; }
let x = 1;
const bump = () => ++x;
const a = await leaf(bump());
const o = await leaf({ n: bump() });
const b = await leaf(o.n);
const c = await leaf(bump());
return [a, o.n, b, c].join(",");
"#,
                "2,3,3,4",
            ),
            (
                r#"
var flog = [];
async function leaf(v) { return v; }
async function bad() { throw "sync-boom"; }
async function* genFinally() {
  try {
    yield "g";
  } finally {
    flog.push("fin:" + await leaf("done"));
  }
}
const out = [];
try { await bad(); } catch (e) { out.push("caught:" + e); }
for await (const v of genFinally()) {
  out.push("yield:" + v);
  break;
}
out.push(flog.join(","));
return out.join("|");
"#,
                "caught:sync-boom|yield:g|fin:done",
            ),
            (
                r#"
async function bad() { throw "sync-boom"; }
await bad();
"#,
                "ERR:sync-boom",
            ),
        ];
        for (body, expected) in cases {
            assert_eq!(run_async(body), expected, "{body}");
        }
    }

    #[test]
    fn parked_async_fn_survives_young_and_full_gc() {
        let mut engine = Engine::new().expect("engine");
        let source = "var go, out = 'waiting'; const gate = new Promise(r => { go = r; }); \
            async function hold() { const obj = { tag: 17 }; let n = 1; const get = () => n; \
            n = 2; const v = await gate; return obj.tag + get() + v; } \
            hold().then(v => { out = String(v); }); 0";
        assert_eq!(engine.eval_script(source).expect("start"), "0");
        engine.realm_mut().vm.collect_young(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        assert_eq!(engine.eval_script("go(23); 0").expect("settle"), "0");
        assert_eq!(engine.eval_script("out").expect("out"), "42");
        assert!(engine.realm().vm.heap.generators.accounting_exact());
    }

    #[test]
    fn inline_async_start_and_for_await_match_v8() {
        let body = r#"
const out = [];
const add = s => out.push(s);
async function syncRet() { return 1; }
add("sync:" + await syncRet());
async function syncThrow() { throw "boom"; }
try { await syncThrow(); } catch (e) { add("caught:" + e + ":" + 2); }
let x = 10;
const runs = [];
for (let i = 0; i < 4; i++) {
  const base = x;
  const get = () => x;
  const value = await (async () => {
    x++;
    return i < 2 ? get() : { v: get() };
  })();
  runs.push(base + ":" + (typeof value === "object" ? value.v : value));
}
add(runs.join(","));
const fin = [];
async function* agA() {
  try { yield "A1"; yield "A2"; } finally { fin.push("fin:A"); }
}
async function useA() {
  const got = [];
  for await (const v of agA()) got.push(v);
  return got.join("/");
}
add(await useA());
async function* agB() {
  try { yield "B1"; yield "B2"; } finally { fin.push("fin:B"); }
}
async function useB() {
  let first;
  for await (const v of agB()) { first = v; break; }
  return first;
}
add(await useB());
async function* agC() {
  try { yield "C1"; throw "ag-err"; } finally { fin.push("fin:C"); }
}
async function useC() {
  let first;
  try {
    for await (const v of agC()) first = v;
  } catch (e) {
    return first + "/err:" + e;
  }
}
add(await useC());
add(fin.join(","));
async function* walk(n) {
  if (n <= 0) return;
  yield n;
  for await (const v of walk(n - 1)) yield v;
}
async function sumWalk(n) {
  let total = 0;
  for await (const v of walk(n)) total += v;
  return total;
}
add("walk:" + await sumWalk(3));
async function sloppyThis() {
  return this === globalThis ? "global" : typeof this + ":" + this;
}
add(await sloppyThis());
add(await sloppyThis.call(7));
return out.join("|");
"#;
        let expected = concat!(
            "sync:1|caught:boom:2|10:11,11:12,12:13,13:14|A1/A2|B1|",
            "C1/err:ag-err|fin:A,fin:B,fin:C|walk:6|global|object:7"
        );
        assert_eq!(run_async(body), expected);
        let locals = (0..300)
            .map(|i| format!("v{i}={i}"))
            .collect::<Vec<_>>()
            .join(",");
        let wide = format!(
            "async function wideFn(x) {{ return (await x) + 1; }} \
             async function wide() {{ let {locals}; \
             return (await wideFn(v299)) + ':' + v298 + ':' + v299; }} \
             return await wide();"
        );
        assert_eq!(run_async(&wide), "300:298:299");
    }
}
