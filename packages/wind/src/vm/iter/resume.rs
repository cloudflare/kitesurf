// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs generators in the current interpreter loop; a step is often only a few instructions.

use core::ops::ControlFlow;

use super::builtin::array_item;
use super::gen_impl::*;
use super::*;
use crate::compiler::bytecode::decode_bx;
use crate::heap::data::{GEN_FLAG_ASYNC, GEN_FLAG_INITIAL, GEN_FLAG_YIELDSTAR};
use crate::vm::call::{pop_frame_cleanup, push_generator, push_suspended};
use crate::vm::frame::{FRAME_COLLECTS, FRAME_FEEDS_LOOP, FRAME_IS_DELEGATE};
use crate::vm::frame::MAX_CALL_DEPTH;
use crate::vm::{
    CallOutcome, NativeCallGuard, ReturnOutcome, VmRunGuard, exception, ic, sign_extend_24, upvalue,
};

mod parked;
use parked::loop_consumer;
pub(crate) use parked::{ParkedGen, resume_parked_fast, spill_parked, yield_parked_fast};

/// What became of one step of a generator: `Item` has the value, and without one it ended.
pub(super) enum Step {
    /// The body runs in the top frame and hands the value over itself.
    Running,
    Item(Option<Value>),
    /// Only a call of `next` can take this step, and nothing has happened yet.
    Call,
    Unhandled,
}

/// Who gets a generator's values: frame flags, and a register of the frame below.
#[derive(Clone, Copy)]
struct Consumer {
    flags: u16,
    dest: u16,
}

/// A loop gets the value where its instruction says, with no result object.
const LOOP: Consumer = Consumer {
    flags: FRAME_FEEDS_LOOP,
    dest: 0,
};

#[inline(always)]
fn feed_value(vm: &mut Vm, dest: u16, value: Value) {
    let skip = dest >> 8;
    if skip != 0 {
        if let Some(caller) = vm.frames.last_mut() {
            caller.pc = caller.pc.wrapping_add(u32::from(skip));
            let slot = caller.reg_base as usize + usize::from(dest as u8);
            if let Some(reg) = vm.regs.get_mut(slot) {
                *reg = value;
            }
        }
        return;
    }
    feed(vm, Some(value));
}

/// Where a suspended generator goes on; its registers stay in its buffer until then.
#[derive(Clone, Copy)]
struct Position {
    closure: ObjectId,
    payload: u32,
    argc: u16,
    pc: u32,
}

/// The `yield*` iterator record and result register; for an array, a position and the array.
#[derive(Clone, Copy)]
struct Delegate {
    iterator: Value,
    next: Value,
    dest: u8,
}

/// Frames here keep their generator in the register below; the general path uses a cold entry.
pub(super) fn runs_in_loop(frame: CallFrame) -> bool {
    frame.flags & (FRAME_IS_GENERATOR | FRAME_HAS_COLD) == FRAME_IS_GENERATOR
}

fn payload_of(vm: &Vm, frame: CallFrame) -> u32 {
    let below = (frame.reg_base as usize).wrapping_sub(1);
    let owner = vm.regs.get(below).and_then(|value| value.as_object());
    owner.map_or(0, |id| vm.heap.kind_payload_of(id).1)
}

fn set_register(vm: &mut Vm, frame: CallFrame, register: u16, value: Value) {
    let slot = frame.reg_base as usize + usize::from(register);
    if let Some(slot) = vm.regs.get_mut(slot) {
        *slot = value;
    }
}

/// The generator of a record whose `next` is still the original method; others go to `begin`.
pub(super) fn original(vm: &Vm, iterator: Value, next: Value) -> Option<ObjectId> {
    let next = next.as_object()?;
    if Some(next) != vm.intrinsics.generator.next {
        return None;
    }
    iterator.as_object()
}

/// The `next` method for a loop over a generator that would only get itself back.
pub(super) fn iterates_itself(vm: &mut Vm, source: Value) -> Option<Value> {
    let id = source.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Generator {
        return None;
    }
    let method = ic::lookup(vm, id, iterator_atom())?;
    let next = ic::lookup(vm, id, Atom::NEXT)?;
    let unchanged = returns_receiver(vm, method, source) && original(vm, source, next).is_some();
    unchanged.then_some(next)
}

/// Moves registers in or out; slice `memory.copy` costs more than a few values do.
#[inline(always)]
pub(super) fn move_values(from: &mut [Value], to: &mut [Value]) {
    for (from, to) in from.iter_mut().zip(to) {
        *to = core::mem::take(from);
    }
}

/// Gives a frame its saved registers and clears the rest, leaving the list ready for reuse.
#[inline(always)]
pub(super) fn move_back(saved: &mut [Value], registers: &mut [Value]) {
    let count = saved.len();
    move_values(saved, registers);
    if count < registers.len() {
        clear_rest(registers, count);
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn clear_rest(registers: &mut [Value], count: usize) {
    registers[count..].fill(Value::UNDEFINED);
}

/// Takes the step of most generators, without `yield*`; `None` leaves `step` to retry.
#[inline(always)]
fn resume_plain(vm: &mut Vm, generator: ObjectId, sent: Value, consumer: Consumer) -> Option<()> {
    let (kind, payload) = vm.heap.kind_payload_of(generator);
    if kind != ObjectKind::Generator || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let data = vm.heap.generators.get_raw(payload)?;
    let started = if data.state == GeneratorState::SuspendedYield {
        true
    } else if data.state == GeneratorState::SuspendedStart {
        false
    } else {
        return None;
    };
    if data.flags != 0 {
        return None;
    }
    let captured = data.has_upvalues();
    let closure = data.closure?;
    let (pc, argc, dest) = (data.pc, data.argc, data.reg as u8);
    let saved_len = data.saved.len();
    let feeds_loop = consumer.flags & FRAME_FEEDS_LOOP != 0;
    let headroom = usize::from(feeds_loop) * parked::LOOP_HEADROOM;
    let cold_idx = if feeds_loop && saved_len > 0 && saved_len < usize::from(u16::MAX) {
        saved_len as u16
    } else {
        u16::MAX
    };
    let base = vm.register_top() + 1 + headroom;
    let place = Place {
        pc,
        ret_dst: consumer.dest,
        flags: FRAME_IS_GENERATOR | consumer.flags,
        cold_idx,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push_generator(vm, closure, place)?;
    vm.regs[base - 1] = Value::from_object(generator);
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
    {
        let registers = &mut vm.regs[base..frame.reg_end as usize];
        move_back(&mut data.saved, registers);
        data.state = GeneratorState::Executing;
    }
    if captured {
        reopen_captured(vm, payload, base);
    }
    if started {
        vm.regs[base + usize::from(dest)] = sent;
    }
    Some(())
}

#[inline(never)]
#[optimize(size)]
pub(crate) fn step_object_iter(vm: &mut Vm, word: u32, payload: u32, instr_pc: u32) -> i32 {
    let Some(frame) = vm.frames.last().copied() else {
        return -1;
    };
    let arg0 = decode_bx(word);
    let iter = frame.reg_base as usize + usize::from(arg0 >> 8);
    let Some(&[iterator, next]) = vm.regs.get(iter..iter + 2) else {
        return -1;
    };
    let next_id = next.as_object();
    if let Some(id) = iterator.as_object()
        && next_id.is_some()
        && next_id == vm.intrinsics.generator.next
    {
        if parked::resume_parked(vm, id, arg0 as u8, payload, instr_pc) {
            return 0;
        }
        if let Some(caller) = vm.frames.last_mut() {
            caller.pc = instr_pc + 2;
        }
        let consumer = loop_consumer(arg0 as u8, payload);
        if resume_plain(vm, id, Value::UNDEFINED, consumer).is_some() {
            return 0;
        }
        return -1;
    }
    if iterator.is_object() && !is_builtin_next(vm, next_id) {
        return 2;
    }
    -1
}

#[inline(always)]
fn is_builtin_next(vm: &Vm, next: Option<ObjectId>) -> bool {
    let Some(id) = next else {
        return false;
    };
    let intrinsics = &vm.intrinsics;
    Some(id) == intrinsics.array_iterator.next
        || Some(id) == intrinsics.map_iterator.next
        || Some(id) == intrinsics.set_iterator.next
        || Some(id) == intrinsics.generator.next
}

/// Copies registers into `saved`, returning whether any value needs the write barrier.
#[inline(always)]
fn save_values(from: &[Value], to: &mut [Value]) -> bool {
    let mut gc = false;
    for (&src, dst) in from.iter().zip(to) {
        *dst = src;
        gc |= src.is_gc_managed();
    }
    gc
}

/// Runs the `yield` of most generators; `None` leaves everything for `handle_yield`.
#[inline]
pub(crate) fn yield_plain(
    vm: &mut Vm,
    source: usize,
    reg: u16,
    instr_pc: u32,
) -> Option<ExtOutcome> {
    let frame = vm.frames.last()?;
    let (flags, dest, reg_base) = (frame.flags, frame.ret_dst, frame.reg_base);
    if flags & (FRAME_IS_GENERATOR | FRAME_HAS_COLD) != FRAME_IS_GENERATOR {
        return None;
    }
    let base = reg_base as usize;
    let value = *vm.regs.get(source)?;
    if flags & FRAME_COLLECTS != 0 {
        // A spread never sends anything back, so the generator need not stop.
        *vm.regs.get_mut(base + usize::from(reg as u8))? = Value::UNDEFINED;
        vm.handle_stack.push(value);
        return Some(ExtOutcome::Continue);
    }
    if flags & (FRAME_IS_DELEGATE | FRAME_IS_INVOKE) != 0
        || vm.open_upvals_top > reg_base
        || vm.frames.len() < 2
    {
        return None;
    }
    if vm.parked_gen.is_some() {
        spill_parked(vm);
    }
    let generator = vm.regs.get(base.wrapping_sub(1))?.as_object()?;
    let payload = vm.heap.kind_payload_of(generator).1;
    if flags & FRAME_FEEDS_LOOP != 0 {
        return parked::park_on_stack(vm, generator, payload, reg, instr_pc, value);
    }
    let mut data = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)?;
    if data.saved.is_empty() {
        // `resume` cuts the registers off; only `store` makes the list longer again.
        return None;
    }
    let count = data.saved.len();
    let gc = save_values(vm.regs.get(base..base + count)?, &mut data.saved);
    data.pc = instr_pc + 2;
    data.reg = reg;
    if data.flags != 0 {
        data.flags &= GEN_FLAG_ASYNC;
        reset_extra(&mut data.extra);
    }
    data.state = GeneratorState::SuspendedYield;
    drop(data);
    if gc {
        vm.heap.generators.note_write(payload);
    }
    vm.frames.pop();
    if flags & FRAME_FEEDS_LOOP != 0 {
        feed_value(vm, dest, value);
        return Some(ExtOutcome::Caught);
    }
    let result = gen_result(vm, value, false);
    Some(settle(vm, dest, result))
}

/// Copies a generator's registers to its frame; `yield*` keeps the saved copy valid.
fn restore(registers: &mut [Value], saved: &[Value]) {
    let count = saved.len().min(registers.len());
    registers[..count].copy_from_slice(&saved[..count]);
    registers[count..].fill(Value::UNDEFINED);
}

/// Makes room for a suspended generator above used registers and moves it there.
fn enter(
    vm: &mut Vm,
    generator: ObjectId,
    position: Position,
    consumer: Consumer,
) -> Option<usize> {
    let base = vm.register_top() + 1;
    let place = Place {
        pc: position.pc,
        ret_dst: consumer.dest,
        flags: FRAME_IS_GENERATOR | consumer.flags,
        ..Place::new(base, usize::from(position.argc))
    };
    let frame = push_suspended(vm, position.closure, place)?;
    // Pushing the frame can cut or overwrite what is above the caller; root first.
    vm.regs[base - 1] = Value::from_object(generator);
    let data = vm.heap.generators.get_raw(position.payload);
    let saved = data.map_or(&[][..], |data| data.saved.as_slice());
    let registers = &mut vm.regs[base..frame.reg_end as usize];
    restore(registers, saved);
    Some(base)
}

/// Makes a suspended generator the top frame; a `yield*` result says what to do.
#[optimize(size)]
fn resume(
    vm: &mut Vm,
    generator: ObjectId,
    sent: Value,
    consumer: Consumer,
) -> Option<Option<Delegate>> {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::UnusualStep);
    let payload = vm.heap.kind_payload_of(generator).1;
    let data = vm.heap.generators.get_raw(payload)?;
    let started = data.state == GeneratorState::SuspendedYield;
    let captured = data.has_upvalues();
    let flags = data.flags;
    if flags & GEN_FLAG_INITIAL != 0 {
        return None;
    }
    let position = Position {
        closure: data.closure?,
        payload,
        argc: data.argc,
        pc: data.pc,
    };
    let dest = data.reg as u8;
    let delegate = (flags & GEN_FLAG_YIELDSTAR != 0).then_some(Delegate {
        iterator: data.delegate(),
        next: data.next_fn(),
        dest,
    });
    let base = enter(vm, generator, position, consumer)?;
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
    {
        data.state = GeneratorState::Executing;
        // Until its `yield*` ends, a generator does not touch its registers, so the copy stays.
        if delegate.is_none() {
            data.saved.clear();
        }
    }
    if captured {
        reopen_captured(vm, payload, base);
    }
    if started && delegate.is_none() {
        vm.regs[base + usize::from(dest)] = sent;
    }
    Some(delegate)
}

#[inline(never)]
#[optimize(size)]
pub(super) fn reopen_captured(vm: &mut Vm, payload: u32, base: usize) {
    let mut list = take_upvalues(vm, payload);
    upvalue::resume_upvalues(vm, base as u32, &list);
    list.clear();
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload)
        && let Some(extra) = data.extra.as_deref_mut()
    {
        extra.saved_upvalues = list;
    }
}

/// Captured cells win over the copies in `saved`, which would keep replaced values alive.
#[inline(never)]
#[optimize(size)]
pub(super) fn close_captured(vm: &mut Vm, payload: u32, first: usize, reg_base: u32) {
    let mut list = take_upvalues(vm, payload);
    upvalue::suspend_into(vm, reg_base, &mut list);
    if list.is_empty() {
        return;
    }
    let Some(mut data) = vm.heap.generators.get_raw_mut(payload) else {
        return;
    };
    for &(offset, _) in &list {
        if let Some(copy) = data.saved.get_mut(first + usize::from(offset)) {
            *copy = Value::UNDEFINED;
        }
    }
    data.extra_mut().saved_upvalues = list;
}

/// Copies a running generator's registers and continuation to its buffer.
fn store(vm: &mut Vm, frame: CallFrame, pc: u32, reg: u16, delegate: Option<Delegate>) {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::UnusualStep);
    let base = frame.reg_base as usize;
    let size = chunk_max_regs(vm, frame.chunk).max(usize::from(frame.argc) + 1);
    let end = (base + size).min(vm.regs.len());
    let payload = payload_of(vm, frame);
    let Some(mut data) = vm.heap.generators.get_raw_mut(payload) else {
        return;
    };
    data.saved.clear();
    data.saved.extend_from_slice(&vm.regs[base..end]);
    data.pc = pc;
    data.reg = reg;
    data.flags = (data.flags & GEN_FLAG_ASYNC)
        | if delegate.is_some() {
            GEN_FLAG_YIELDSTAR
        } else {
            0
        };
    if let Some(delegate) = delegate {
        let extra = data.extra_mut();
        extra.yielded = Value::UNDEFINED;
        extra.delegate = delegate.iterator;
        extra.next = delegate.next;
    } else {
        reset_extra(&mut data.extra);
    }
}

/// Suspends the top generator and those waiting in `yield*`; returns the last frame.
#[inline(never)]
#[optimize(size)]
fn park(vm: &mut Vm, mut frame: CallFrame) -> CallFrame {
    loop {
        let payload = payload_of(vm, frame);
        if vm.open_upvals_top > frame.reg_base {
            close_captured(vm, payload, 0, frame.reg_base);
        }
        if let Some(mut data) = vm
            .heap
            .generators
            .get_raw_mut_storing(payload, Value::UNDEFINED)
        {
            data.state = GeneratorState::SuspendedYield;
        }
        pop_frame_cleanup(vm, frame);
        if !frame.has_flag(FRAME_IS_DELEGATE) {
            return frame;
        }
        let Some(waiting) = vm.frames.last().copied() else {
            return frame;
        };
        frame = waiting;
    }
}

/// Hands a value or return to whoever asked; loops ignore the returned value.
#[inline(never)]
#[optimize(size)]
fn deliver(vm: &mut Vm, frame: CallFrame, value: Value, done: bool) -> ExtOutcome {
    if frame.is_invoke() {
        if !done {
            vm.handle_stack.push(value);
        }
        return ExtOutcome::Unhandled;
    }
    if frame.has_flag(FRAME_FEEDS_LOOP) {
        if done {
            feed(vm, None);
        } else {
            feed_value(vm, frame.ret_dst, value);
        }
        return ExtOutcome::Caught;
    }
    let result = gen_result(vm, value, done);
    settle(vm, frame.ret_dst, result)
}

/// Completes the `IterStep` the top frame waits in; its instruction names the rest.
#[inline(always)]
fn feed(vm: &mut Vm, item: Option<Value>) {
    let Some(caller) = vm.frames.last_mut() else {
        return;
    };
    let after = caller.pc as usize;
    let body = vm
        .chunks
        .get(caller.chunk)
        .and_then(|entry| entry.as_resident());
    let words = body.and_then(|body| body.code.get(after.wrapping_sub(2)..after));
    let Some(&[header, payload]) = words else {
        return;
    };
    caller.pc = (i64::from(caller.pc) + sign_extend_24(payload)) as u32;
    let registers = decode_bx(header);
    let base = caller.reg_base as usize;
    let regs = BuiltinIter {
        value: base + usize::from(registers as u8),
        iter: base + usize::from(registers >> 8),
    };
    regs.store(vm, item);
}

/// Completes the call the top frame waits in; an error is thrown there too.
fn settle(vm: &mut Vm, dest: u16, result: Result<Value, JsError>) -> ExtOutcome {
    let Some(caller) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let error = match result {
        Ok(value) => {
            set_register(vm, caller, dest, value);
            return ExtOutcome::Caught;
        }
        Err(error) => error,
    };
    match exception::raise_error(vm, caller.pc.saturating_sub(1), error) {
        OpResult::Unhandled => ExtOutcome::Unhandled,
        _ => ExtOutcome::Caught,
    }
}

/// Runs `yield value` when `yield_plain` cannot; a spread never gets here.
pub(super) fn yield_value(
    vm: &mut Vm,
    frame: CallFrame,
    value: Value,
    reg: u16,
    instr_pc: u32,
) -> ExtOutcome {
    if vm.parked_gen.is_some() {
        spill_parked(vm);
    }
    store(vm, frame, instr_pc + 2, reg, None);
    let consumer = park(vm, frame);
    deliver(vm, consumer, value, false)
}

/// Runs `yield* source`; stores registers first because the iterator can suspend us.
#[optimize(size)]
pub(super) fn yield_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    source: Value,
    reg: u16,
    instr_pc: u32,
) -> ExtOutcome {
    if vm.parked_gen.is_some() {
        spill_parked(vm);
    }
    let (iterator, next) = if source
        .as_object()
        .is_some_and(|id| builtin::is_plain_array(vm, id))
    {
        (Value::from_i32(0), source)
    } else {
        match iterator_from(vm, host, source, false) {
            Ok(record) => record,
            Err(error) => return raise_step_error(vm, instr_pc, error),
        }
    };
    let delegate = Delegate {
        iterator,
        next,
        dest: reg as u8,
    };
    store(vm, frame, instr_pc + 2, reg, Some(delegate));
    if let Some(top) = vm.frames.last_mut() {
        top.pc = instr_pc + 2;
    }
    let step = follow(vm, host, delegate, Value::UNDEFINED);
    let Some(waiting) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    match step {
        Step::Running => ExtOutcome::Caught,
        Step::Unhandled => ExtOutcome::Unhandled,
        Step::Item(item) => {
            let consumer = park(vm, waiting);
            deliver(vm, consumer, item.unwrap_or_default(), false)
        }
        Step::Call => {
            let frame = park(vm, waiting);
            // Leaves the step to the general path: all generators are suspended before page calls.
            if frame.is_invoke() {
                return ExtOutcome::Unhandled;
            }
            if frame.has_flag(FRAME_FEEDS_LOOP) {
                return ExtOutcome::Caught;
            }
            let receiver = vm.top_reg_base() + usize::from(frame.ret_dst) + 1;
            let generator = vm.regs.get(receiver).copied().unwrap_or_default();
            let result = generator_method(vm, host, generator, &[], GenOp::Next);
            settle(vm, frame.ret_dst, result)
        }
    }
}

#[optimize(size)]
fn begin(
    vm: &mut Vm,
    generator: ObjectId,
    sent: Value,
    consumer: Consumer,
) -> Result<ControlFlow<Step, Delegate>, JsError> {
    let (kind, payload) = vm.heap.kind_payload_of(generator);
    let data = vm.heap.generators.get_raw(payload);
    // An async generator has the same kind; its queue tells it apart, even after it ends.
    match data.filter(|data| kind == ObjectKind::Generator && !data.is_async_queue()) {
        Some(data) if data.state == GeneratorState::Completed => {
            return Ok(ControlFlow::Break(Step::Item(None)));
        }
        Some(data) if data.state != GeneratorState::Executing => {}
        // The method itself throws for a running generator and other objects; both paths match.
        _ => return Ok(ControlFlow::Break(Step::Call)),
    }
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(stack_error());
    }
    match resume(vm, generator, sent, consumer) {
        Some(Some(delegate)) => Ok(ControlFlow::Continue(delegate)),
        Some(None) => Ok(ControlFlow::Break(Step::Running)),
        None => Ok(ControlFlow::Break(Step::Call)),
    }
}

/// Takes a step of the iterator the top generator waits for; the caller suspends it.
#[inline(never)]
#[optimize(size)]
fn follow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, mut delegate: Delegate, sent: Value) -> Step {
    loop {
        let Some(frame) = vm.frames.last().copied() else {
            return Step::Unhandled;
        };
        let collects = frame.flags & FRAME_COLLECTS;
        let consumer = Consumer {
            flags: FRAME_IS_DELEGATE | collects,
            dest: u16::from(delegate.dest),
        };
        let step = match original(vm, delegate.iterator, delegate.next) {
            Some(inner) => begin(vm, inner, sent, consumer),
            None => builtin_item(vm, host, frame, &mut delegate).map(ControlFlow::Break),
        };
        match step {
            Ok(ControlFlow::Continue(inner)) => delegate = inner,
            Ok(ControlFlow::Break(Step::Item(Some(value)))) if collects != 0 => {
                vm.handle_stack.push(value);
            }
            Ok(ControlFlow::Break(Step::Item(None))) => {
                set_register(vm, frame, consumer.dest, Value::UNDEFINED);
                return Step::Running;
            }
            Ok(ControlFlow::Break(step)) => return step,
            Err(error) => {
                return match exception::raise_error(vm, frame.pc.saturating_sub(2), error) {
                    OpResult::Unhandled => Step::Unhandled,
                    _ => Step::Running,
                };
            }
        }
    }
}

fn builtin_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    delegate: &mut Delegate,
) -> Result<Step, JsError> {
    let Some(position) = delegate.iterator.as_i32() else {
        let item = advance_builtin(vm, host, delegate.iterator, delegate.next)?;
        return Ok(item.map_or(Step::Call, Step::Item));
    };
    delegate.iterator = Value::from_i32(position.saturating_add(1));
    let payload = payload_of(vm, frame);
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
        && let Some(extra) = data.extra.as_deref_mut()
    {
        extra.delegate = delegate.iterator;
    }
    array_item(vm, host, delegate.next, position).map(Step::Item)
}

/// Gives the `yield*` over an array a real iterator, in case the page added methods.
pub(super) fn open_array_delegate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    payload: u32,
) -> Result<(), JsError> {
    let (position, array) = match vm.heap.generators.get_raw(payload) {
        Some(data) => match data.delegate().as_i32() {
            Some(position) => (position, data.next_fn()),
            None => return Ok(()),
        },
        None => return Ok(()),
    };
    let iterator = crate::builtins::array::iterator_at(vm, host, array, position)?;
    let next = vm.intrinsics.array_iterator.next.map(Value::from_object);
    if let Some(mut data) = vm.heap.generators.get_raw_mut_same_bytes(payload)
        && let Some(extra) = data.extra.as_deref_mut()
    {
        extra.delegate = iterator;
        extra.next = next.unwrap_or_default();
    }
    Ok(())
}

#[inline(never)]
#[optimize(size)]
fn step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    sent: Value,
    consumer: Consumer,
) -> Result<Step, JsError> {
    if vm.parked_gen.is_some() {
        spill_parked(vm);
    }
    let delegate = match begin(vm, generator, sent, consumer)? {
        ControlFlow::Break(step) => return Ok(step),
        ControlFlow::Continue(delegate) => delegate,
    };
    let step = follow(vm, host, delegate, sent);
    if matches!(step, Step::Item(_) | Step::Call)
        && let Some(waiting) = vm.frames.last().copied()
    {
        park(vm, waiting);
    }
    Ok(step)
}

/// Takes a step for the top loop frame; errors search for handlers from `resume_pc`.
pub(super) fn step_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    resume_pc: u32,
) -> Result<Step, JsError> {
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = resume_pc;
    }
    step(vm, host, generator, Value::UNDEFINED, LOOP)
}

/// Runs a call of the original `next`; `None` leaves the call to the method.
#[inline(never)]
#[optimize(size)]
pub(crate) fn call_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    argc: u8,
    resume_pc: u32,
) -> Option<CallOutcome> {
    if vm.parked_gen.is_some() {
        spill_parked(vm);
    }
    let generator = vm.regs.get(window + 1)?.as_object()?;
    let argument = vm.regs.get(window + 2).filter(|_| argc > 0);
    let sent = argument.copied().unwrap_or_default();
    let caller = vm.frames.last_mut()?;
    caller.pc = resume_pc;
    let dest = window.checked_sub(caller.reg_base as usize)? as u16;
    let consumer = Consumer { flags: 0, dest };
    if resume_plain(vm, generator, sent, consumer).is_some() {
        return Some(CallOutcome::Pushed);
    }
    let result = match step(vm, host, generator, sent, consumer) {
        Ok(Step::Running) => return Some(CallOutcome::Pushed),
        Ok(Step::Call) => return None,
        Ok(Step::Unhandled) => return Some(CallOutcome::Unhandled),
        Ok(Step::Item(item)) => gen_result(vm, item.unwrap_or_default(), item.is_none()),
        Err(error) => Err(error),
    };
    Some(match settle(vm, dest, result) {
        ExtOutcome::Unhandled => CallOutcome::Unhandled,
        _ => CallOutcome::Caught,
    })
}

/// Ends the top generator with its return value, if the frame belongs to this file.
#[optimize(size)]
pub(crate) fn finish_generator(vm: &mut Vm, value: Value) -> Option<ReturnOutcome> {
    let top = vm.frames.last().copied();
    let frame = top.filter(|frame| runs_in_loop(*frame))?;
    if vm.open_upvals_top > frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    abandon_generator(vm, frame);
    pop_frame_cleanup(vm, frame);
    if frame.has_flag(FRAME_IS_DELEGATE)
        && let Some(waiting) = vm.frames.last().copied()
    {
        set_register(vm, waiting, frame.ret_dst, value);
        return Some(ReturnOutcome::Resumed);
    }
    Some(match deliver(vm, frame, value, true) {
        ExtOutcome::Unhandled => ReturnOutcome::Invoked(value),
        _ => ReturnOutcome::Resumed,
    })
}

/// Ends a generator of a frame removed for good, including on error.
pub(crate) fn abandon_generator(vm: &mut Vm, frame: CallFrame) {
    if runs_in_loop(frame) {
        complete_generator(vm, payload_of(vm, frame));
    }
}

/// Takes a step for native code, reading values from the handle stack.
#[inline(never)]
#[optimize(size)]
fn step_nested(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    flags: u16,
) -> Result<Step, JsError> {
    let Some(stack) = NativeCallGuard::enter(vm) else {
        return Err(stack_error());
    };
    VmRunGuard::run(stack.vm, |vm| {
        vm.clear_pending_thrown();
        let first = vm.handle_stack.len();
        let consumer = Consumer {
            flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | flags,
            dest: 0,
        };
        let result = step(vm, host, generator, Value::UNDEFINED, consumer);
        let failed = match &result {
            Ok(Step::Running) => {
                #[cfg(test)]
                crate::counters::count(crate::counters::Event::NestedRun);
                vm.run_top_frame(host).err()
            }
            Ok(Step::Unhandled) => Some(vm.take_failure(host)),
            _ => None,
        };
        let Some(error) = failed else {
            return result;
        };
        vm.handle_stack.truncate(first);
        Err(error)
    })
}

fn has_ended(vm: &Vm, generator: ObjectId) -> bool {
    let payload = vm.heap.kind_payload_of(generator).1;
    let data = vm.heap.generators.get_raw(payload);
    data.is_some_and(|data| data.state == GeneratorState::Completed)
}

/// Takes a step for a built-in that runs page code between values.
pub(super) fn advance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
) -> Result<Option<Option<Value>>, JsError> {
    let first = vm.handle_stack.len();
    match step_nested(vm, host, generator, FRAME_FEEDS_LOOP)? {
        Step::Item(item) => return Ok(Some(item)),
        Step::Call | Step::Unhandled => return Ok(None),
        Step::Running => {}
    }
    if vm.handle_stack.len() > first {
        return Ok(Some(vm.handle_stack.pop()));
    }
    Ok(has_ended(vm, generator).then_some(None))
}

/// Appends and roots all values the generator yields; false means it waits on the page.
#[optimize(size)]
pub(super) fn collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    const KEPT: usize = 1024;
    let first = vm.handle_stack.len();
    let step = step_nested(vm, host, generator, FRAME_COLLECTS)?;
    for index in first..vm.handle_stack.len() {
        let value = vm.handle_stack[index];
        vm.root_temp(value);
        out.push(value);
    }
    vm.handle_stack.truncate(first);
    if vm.handle_stack.capacity() > KEPT {
        vm.handle_stack.shrink_to(KEPT);
    }
    // Only a generator that ran can be asked for its state; other objects throw on `next`.
    Ok(match step {
        Step::Running => has_ended(vm, generator),
        step => matches!(step, Step::Item(None)),
    })
}

#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod tests;
