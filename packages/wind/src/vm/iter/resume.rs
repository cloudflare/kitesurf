// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs generators in the current interpreter loop. One step is often only a few instructions
//! long, so a nested loop, a cold frame and a result object would each cost more than its work.

use core::ops::ControlFlow;
use alloc::vec::Vec;

use super::builtin::array_item;
use super::gen_impl::*;
use super::*;
use crate::compiler::bytecode::decode_bx;
use crate::heap::data::{GEN_FLAG_ASYNC, GEN_FLAG_INITIAL, GEN_FLAG_INLINE_THIS, GEN_FLAG_YIELDSTAR};
use crate::vm::call::{pop_frame_cleanup, push_generator, push_suspended};
use crate::vm::frame::{FRAME_COLLECTS, FRAME_FEEDS_LOOP, FRAME_IS_DELEGATE, MAX_CALL_DEPTH};
use crate::vm::{
    CallOutcome, NativeCallGuard, ReturnOutcome, VmRunGuard, exception, ic, sign_extend_24, upvalue,
};

mod object;
mod parked;
use object::save_values;
pub(super) use object::copy_values;
pub(crate) use object::step_object_iter;
pub(crate) use parked::{
    ParkedSlot, park_first_yield, resume_parked_fast, spill_parked, yield_parked_running,
};
pub(super) use parked::try_discard_parked;

/// What became of one step of a generator. `Item` has the value already, and without one the
/// generator has ended.
pub(super) enum Step {
    /// The body runs in the top frame. It hands the value over by itself, so there is nothing
    /// left to do for whoever asked for it.
    Running,
    Item(Option<Value>),
    /// Only a call of `next` can take this step. Nothing of it has happened yet, so the page
    /// cannot tell that there was an attempt.
    Call,
    Unhandled,
}

/// Who gets the values of a generator. The flags go to its frame, and `dest` is a register of
/// the frame below.
#[derive(Clone, Copy)]
struct Consumer {
    flags: u16,
    dest: u16,
}

/// A loop gets the value where its instruction says, and has no use for a result object.
const LOOP: Consumer = Consumer {
    flags: FRAME_FEEDS_LOOP,
    dest: 0,
};

#[inline(always)]
fn feed_value(vm: &mut Vm, dest: u16, value: Value) {
    let skip = dest >> 8;
    if skip != 0 {
        if let Some(caller) = vm.frames.last_mut() {
            let pc = caller.pc().wrapping_add(u32::from(skip));
            caller.set_pc(pc);
            let slot = caller.reg_base() as usize + usize::from(dest as u8);
            if let Some(reg) = vm.regs.get_mut(slot) {
                *reg = value;
            }
        }
        return;
    }
    feed(vm, Some(value));
}

/// Where a suspended generator goes on, as its buffer has it. The registers stay there until
/// the frame has room for them.
#[derive(Clone, Copy)]
struct Position {
    closure: ObjectId,
    payload: u32,
    argc: u16,
    pc: u32,
}

/// The iterator record of a `yield*`, and the register for what the iterator returns. For an
/// array, `iterator` is a position and `next` the array, as in a loop over one.
#[derive(Clone, Copy)]
struct Delegate {
    iterator: Value,
    next: Value,
    dest: u8,
}

/// Frames of this file have their generator in the register below their own. Those of the
/// general path have it in a cold entry, which costs more to create than most steps.
pub(super) fn runs_in_loop(frame: CallFrame) -> bool {
    frame.flags() & (FRAME_IS_GENERATOR | FRAME_HAS_COLD) == FRAME_IS_GENERATOR
        && frame.cold_idx() != 0
}

fn payload_of_opt(vm: &Vm, frame: CallFrame) -> Option<u32> {
    let below = (frame.reg_base() as usize).wrapping_sub(1);
    let id = vm.regs.get(below).and_then(|value| value.as_object())?;
    Some(vm.heap.kind_payload_of(id).1)
}

fn payload_of(vm: &Vm, frame: CallFrame) -> u32 {
    payload_of_opt(vm, frame).unwrap_or(0)
}

fn set_register(vm: &mut Vm, frame: CallFrame, register: u16, value: Value) {
    let slot = frame.reg_base() as usize + usize::from(register);
    if let Some(slot) = vm.regs.get_mut(slot) {
        *slot = value;
    }
}

/// The generator of an iterator record whose `next` is still the original method. Any other
/// object can be in such a record too, and `begin` leaves those to the method.
pub(super) fn original(vm: &Vm, iterator: Value, next: Value) -> Option<ObjectId> {
    let next = next.as_object()?;
    if Some(next) != vm.intrinsics.generator.next {
        return None;
    }
    iterator.as_object()
}

/// The `next` method for a loop over `source`, when `source` is a generator and the loop would
/// only get the same object back. A page can replace either method on any object in between.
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

/// Moves registers into a frame or out of it. Most functions have only a few. Slice methods copy
/// them with `memory.copy`, a call out of the compiled code that costs more than the values do.
#[inline(always)]
pub(super) fn move_values(from: &mut [Value], to: &mut [Value]) {
    for (from, to) in from.iter_mut().zip(to) {
        *to = core::mem::take(from);
    }
}

/// Gives a frame back the registers that its function saved, and clears those it did not. The
/// saved ones are gone afterwards, which leaves the list as long as the next suspension needs it.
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
fn clear_rest(registers: &mut [Value], count: usize) {
    registers[count..].fill(Value::UNDEFINED);
}

/// Copies `registers` into the saved list of a suspended generator.
#[inline(always)]
pub(super) fn save_registers(data: &mut GeneratorData, registers: &[Value]) -> bool {
    debug_assert!(!data.saved_stale);
    data.saved.clear();
    data.saved.resize(registers.len(), Value::UNDEFINED);
    copy_values(registers, &mut data.saved)
}

/// Writes where a suspended generator goes on. Returns whether its closure changed.
#[inline(always)]
pub(super) fn set_position(
    data: &mut GeneratorData,
    closure: ObjectId,
    pc: u32,
    argc: u16,
    reg: u16,
) -> bool {
    let changed = data.closure != Some(closure);
    data.state = GeneratorState::SuspendedYield;
    data.closure = Some(closure);
    data.pc = pc;
    data.argc = argc;
    data.reg = reg;
    changed
}

/// Clears the yielded value and the delegation of a suspended generator without allocating.
#[inline(always)]
pub(super) fn clear_extra(data: &mut GeneratorData) {
    if let Some(extra) = data.extra.as_deref_mut() {
        extra.yielded = Value::UNDEFINED;
        extra.delegate = Value::UNDEFINED;
        extra.next = Value::UNDEFINED;
    }
}

/// Writes the value a resumed generator receives, or marks a `for await` loop exhausted.
#[inline(always)]
pub(super) fn write_resume_value(
    regs: &mut [Value],
    base: usize,
    end: usize,
    reg: u16,
    value: Value,
) {
    let (offset, value) = if value.is_empty() {
        (usize::from(reg >> 8), Value::TRUE)
    } else {
        (usize::from(reg as u8), value)
    };
    let slot = base + offset;
    if slot < end
        && let Some(slot) = regs.get_mut(slot)
    {
        *slot = value;
    }
}

/// Takes the step of most generators: it starts or goes on after a `yield`, and no `yield*` waits.
/// `None` leaves everything as it was, and then `step` looks at all that can be different.
#[inline(always)]
fn resume_plain(vm: &mut Vm, generator: ObjectId, sent: Value, consumer: Consumer) -> Option<()> {
    let (kind, payload) = vm.heap.kind_payload_of(generator);
    if kind != ObjectKind::Generator || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let data = vm.heap.generators.get_raw(payload)?;
    let started = data.state == GeneratorState::SuspendedYield;
    if !started && data.state != GeneratorState::SuspendedStart {
        return None;
    }
    if data.flags & !GEN_FLAG_INLINE_THIS != 0 {
        return None;
    }
    let captured = data.has_upvalues();
    let closure = data.closure?;
    let inline = data.flags & GEN_FLAG_INLINE_THIS != 0;
    let pc = if inline { 0 } else { data.pc };
    let (argc, dest) = (data.argc, data.reg as u8);
    let feeds_loop = consumer.flags & FRAME_FEEDS_LOOP != 0;
    let headroom = usize::from(feeds_loop) * parked::LOOP_HEADROOM;
    let base = vm.register_top() + 1 + headroom;
    let place = Place {
        pc,
        ret_dst: consumer.dest,
        flags: FRAME_IS_GENERATOR | consumer.flags,
        cold_idx: u16::MAX,
        ..Place::new(base, usize::from(argc))
    };
    let frame = push_generator(vm, closure, place)?;
    let count = (frame.reg_end() - frame.reg_base()) as usize;
    let fits = feeds_loop && count > 0 && count < usize::from(u16::MAX);
    if fits && let Some(top) = vm.frames.last_mut() {
        top.set_cold_idx(count as u16);
    }
    vm.regs[base - 1] = Value::from_object(generator);
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
    {
        let registers = &mut vm.regs[base..frame.reg_end() as usize];
        create::take_start_or_saved(&mut data, registers, started);
    }
    if captured {
        reopen_captured(vm, payload, base);
    }
    if started {
        vm.regs[base + usize::from(dest)] = sent;
    }
    Some(())
}

/// Runs the `yield` of most generators: its value goes to a spread, a loop or a call right below,
/// and no closure shares a variable. `None` leaves everything as it was, for `handle_yield`.
#[inline]
pub(crate) fn yield_plain(
    vm: &mut Vm,
    source: usize,
    reg: u16,
    instr_pc: u32,
) -> Option<ExtOutcome> {
    let frame = vm.frames.last()?;
    let (flags, dest, reg_base) = (frame.flags(), frame.ret_dst(), frame.reg_base());
    if flags & (FRAME_IS_GENERATOR | FRAME_HAS_COLD) != FRAME_IS_GENERATOR {
        return None;
    }
    let base = reg_base as usize;
    let value = *vm.regs.get(source)?;
    if flags & FRAME_COLLECTS != 0 {
        // A spread never sends anything back, so its generator need not stop. The `yield` gives
        // `undefined` at once.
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
    debug_assert!(!data.saved_stale);
    if data.saved.is_empty() {
        // `resume` cuts the registers off, and only `store` makes the list longer again.
        // The next step can then come here.
        return None;
    }
    let count = data.saved.len();
    let gc = save_values(vm.regs.get(base..base + count)?, &mut data.saved);
    data.pc = instr_pc + 2;
    data.reg = reg;
    if data.flags != 0 {
        data.flags &= GEN_FLAG_ASYNC;
        clear_extra(&mut data);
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

/// Makes room for a suspended generator above all registers that are in use, and moves it there.
/// The generator itself gets the first register, which belongs to no function.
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
    // Pushing the frame can cut or overwrite what is above the caller.
    // So nothing gets its registers before that.
    vm.regs[base - 1] = Value::from_object(generator);
    let data = vm.heap.generators.get_raw(position.payload);
    let registers = &mut vm.regs[base..frame.reg_end() as usize];
    if let Some(this) = data.and_then(GeneratorData::inline_this) {
        registers[0] = this;
        registers[1..].fill(Value::UNDEFINED);
    } else {
        create::restore(registers, data.map_or(&[][..], |d| d.saved.as_slice()));
    }
    Some(base)
}

/// Makes a suspended generator the top frame. `None` leaves everything as it was. When the
/// generator waits in a `yield*`, the result says for what, and that has to take the step.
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
    let inline = flags & GEN_FLAG_INLINE_THIS != 0;
    let position = Position {
        closure: data.closure?,
        payload,
        argc: data.argc,
        pc: if inline { 0 } else { data.pc },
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
        if inline {
            data.flags &= !GEN_FLAG_INLINE_THIS;
            data.pc = 0;
        }
        data.state = GeneratorState::Executing;
        // Until its `yield*` ends, a generator does not touch its registers. So the copy
        // stays valid, and the next value of the delegate needs no new one.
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
pub(super) fn reopen_captured(vm: &mut Vm, payload: u32, base: usize) {
    let data = vm.heap.generators.get_raw_mut(payload);
    let list = data.map(|mut data| {
        data.extra
            .as_deref_mut()
            .map(|extra| core::mem::take(&mut extra.saved_upvalues))
            .unwrap_or_default()
    });
    let mut list = list.unwrap_or_default();
    upvalue::resume_upvalues(vm, base as u32, &list);
    list.clear();
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload)
        && let Some(extra) = data.extra.as_deref_mut()
    {
        extra.saved_upvalues = list;
    }
}

/// Closures that share variables with a suspended function use the cells. The copies of those in
/// `saved`, from `first` on, would only keep values alive that a closure has replaced since.
#[inline(never)]
pub(super) fn close_captured(vm: &mut Vm, payload: u32, first: usize, reg_base: u32) {
    let data = vm.heap.generators.get_raw_mut(payload);
    let list = data.map(|mut data| {
        data.extra
            .as_deref_mut()
            .map(|extra| core::mem::take(&mut extra.saved_upvalues))
            .unwrap_or_default()
    });
    let mut list = list.unwrap_or_default();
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

/// Copies the registers of a running generator to its buffer, along with where it continues.
/// These are fewer than its frame can own: `apply` adds some, which are free after the call.
fn store(vm: &mut Vm, frame: CallFrame, pc: u32, reg: u16, delegate: Option<Delegate>) {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::UnusualStep);
    let base = frame.reg_base() as usize;
    let size = chunk_max_regs(vm, frame.chunk()).max(usize::from(frame.argc()) + 1);
    let end = (base + size).min(vm.regs.len());
    let payload = payload_of(vm, frame);
    let Some(mut data) = vm.heap.generators.get_raw_mut(payload) else {
        return;
    };
    save_registers(&mut data, &vm.regs[base..end]);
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
        clear_extra(&mut data);
    }
}

/// Suspends the generator in the top frame and those that wait for it in a `yield*`. The
/// result is the frame of the last one, which knows who asked for the value.
fn park(vm: &mut Vm, mut frame: CallFrame) -> CallFrame {
    loop {
        let payload = payload_of(vm, frame);
        if vm.open_upvals_top > frame.reg_base() {
            close_captured(vm, payload, 0, frame.reg_base());
        }
        if let Some(mut data) = vm
            .heap
            .generators
            .get_raw_mut_storing(payload, Value::UNDEFINED)
        {
            data.state = GeneratorState::SuspendedYield;
        }
        let child_base = frame.reg_base() as usize;
        let child_gen = vm
            .regs
            .get(child_base.wrapping_sub(1))
            .copied()
            .unwrap_or(Value::UNDEFINED);
        pop_frame_cleanup(vm, frame);
        if !frame.has_flag(FRAME_IS_DELEGATE) {
            return frame;
        }
        let Some(waiting) = vm.frames.last().copied() else {
            return frame;
        };
        if frame.ret_dst() & crate::vm::frame::DELEGATE_UNSTORED != 0 {
            let base_roots = vm.enter_roots();
            vm.root_temp(child_gen);
            ensure_materialized(vm, waiting);
            vm.exit_roots(base_roots);
            let waiting_end = (waiting.reg_end() as usize).min(vm.regs.len());
            if child_base < waiting_end {
                vm.regs[child_base..waiting_end].fill(Value::UNDEFINED);
            }
            let next = vm
                .intrinsics
                .generator
                .next
                .map_or(Value::UNDEFINED, Value::from_object);
            let raw_reg = frame.ret_dst() & !crate::vm::frame::DELEGATE_UNSTORED;
            let delegate = Delegate {
                iterator: child_gen,
                next,
                dest: raw_reg as u8,
            };
            store(vm, waiting, waiting.pc(), raw_reg, Some(delegate));
        }
        frame = waiting;
    }
}

/// Hands a value, or what the generator returned, to whoever asked for it. Loops do not look
/// at the returned value, so only a call gets that.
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
            feed_value(vm, frame.ret_dst(), value);
        }
        return ExtOutcome::Caught;
    }
    let result = gen_result(vm, value, done);
    settle(vm, frame.ret_dst(), result)
}

/// Completes the `IterStep` that the top frame waits in. The instruction itself names the
/// registers and the jump, so the frame of the generator need not remember them.
#[inline(always)]
fn feed(vm: &mut Vm, item: Option<Value>) {
    let Some(caller) = vm.frames.last_mut() else {
        return;
    };
    let after = caller.pc() as usize;
    let body = vm
        .chunks
        .get(caller.chunk())
        .and_then(|entry| entry.as_resident());
    let words = body.and_then(|body| body.code.get(after.wrapping_sub(2)..after));
    let Some(&[header, payload]) = words else {
        return;
    };
    let next = (i64::from(caller.pc()) + sign_extend_24(payload)) as u32;
    caller.set_pc(next);
    let registers = decode_bx(header);
    let base = caller.reg_base() as usize;
    let regs = BuiltinIter {
        value: base + usize::from(registers as u8),
        iter: base + usize::from(registers >> 8),
    };
    regs.store(vm, item);
}

/// Completes the call that the top frame waits in. An error is thrown there too, as the frame
/// of the generator is gone.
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
    match exception::raise_error(vm, caller.pc().saturating_sub(1), error) {
        OpResult::Unhandled => ExtOutcome::Unhandled,
        _ => ExtOutcome::Caught,
    }
}

/// Runs `yield value` in a frame of this file when `yield_plain` cannot. A generator that runs
/// for a spread never gets here.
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
    let base_roots = vm.enter_roots();
    vm.root_temp(value);
    ensure_materialized(vm, frame);
    store(vm, frame, instr_pc + 2, reg, None);
    let consumer = park(vm, frame);
    vm.exit_roots(base_roots);
    deliver(vm, consumer, value, false)
}

/// Runs `yield* source` in a frame of this file. It stores the registers first, because the
/// iterator may suspend this generator along with itself.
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
    let object = source.as_object();
    let record = if let Some(id) = object
        && let Some(next) = builtin::plain_generator_next(vm, id)
    {
        Ok((source, next))
    } else if object.is_some_and(|id| builtin::is_plain_array(vm, id)) {
        Ok((Value::from_i32(0), source))
    } else {
        iterator_from(vm, host, source, false)
    };
    let (iterator, next) = match record {
        Ok(record) => record,
        Err(error) => return raise_step_error(vm, instr_pc, error),
    };
    let delegate = Delegate {
        iterator,
        next,
        dest: reg as u8,
    };
    let base_roots = vm.enter_roots();
    vm.root_temp(delegate.iterator);
    vm.root_temp(delegate.next);
    ensure_materialized(vm, frame);
    vm.exit_roots(base_roots);
    store(vm, frame, instr_pc + 2, reg, Some(delegate));
    if let Some(top) = vm.frames.last_mut() {
        top.set_pc(instr_pc + 2);
    }
    let step = follow(vm, host, delegate, Value::UNDEFINED);
    let Some(waiting) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    match step {
        Step::Running => ExtOutcome::Caught,
        Step::Unhandled => ExtOutcome::Unhandled,
        Step::Item(item) => {
            let value = item.unwrap_or_default();
            let base_roots = vm.enter_roots();
            vm.root_temp(value);
            let consumer = park(vm, waiting);
            vm.exit_roots(base_roots);
            deliver(vm, consumer, value, false)
        }
        Step::Call => {
            let frame = park(vm, waiting);
            // Leaves the step to the general path. All generators are suspended again right
            // before they call the iterator of the page, so `next` with `undefined` does the rest.
            if frame.is_invoke() {
                return ExtOutcome::Unhandled;
            }
            if frame.has_flag(FRAME_FEEDS_LOOP) {
                return ExtOutcome::Caught;
            }
            let receiver = vm.top_reg_base() + usize::from(frame.ret_dst()) + 1;
            let generator = vm.regs.get(receiver).copied().unwrap_or_default();
            let result = generator_method(vm, host, generator, &[], GenOp::Next);
            settle(vm, frame.ret_dst(), result)
        }
    }
}

fn begin(
    vm: &mut Vm,
    generator: ObjectId,
    sent: Value,
    consumer: Consumer,
) -> Result<ControlFlow<Step, Delegate>, JsError> {
    let (kind, payload) = vm.heap.kind_payload_of(generator);
    let data = vm.heap.generators.get_raw(payload);
    // An async generator is an object of the same kind. Its queue tells it apart, also once it
    // has ended, and `next` of plain generators has to refuse it.
    match data.filter(|data| kind == ObjectKind::Generator && !data.is_async_queue()) {
        Some(data) if data.state == GeneratorState::Completed => {
            return Ok(ControlFlow::Break(Step::Item(None)));
        }
        Some(data) if data.state != GeneratorState::Executing => {}
        // The method itself throws for a generator that runs already, and for other objects.
        // Its errors have to be the same on both paths.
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

fn range_error() -> JsError {
    JsError::new(crate::error::ErrorKind::RangeError, "Invalid array length")
}

fn raise_follow(vm: &mut Vm, frame: CallFrame, first: usize, error: JsError) -> Step {
    match exception::raise_error(vm, frame.pc().saturating_sub(2), error) {
        OpResult::Unhandled => {
            vm.handle_stack.truncate(first);
            Step::Unhandled
        }
        _ => Step::Running,
    }
}

/// Takes a step of the iterator that the generator in the top frame waits for. After an item
/// or `Call` that generator still waits, and the caller has to suspend it.
fn follow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, mut delegate: Delegate, sent: Value) -> Step {
    let first = vm.handle_stack.len();
    loop {
        let Some(frame) = vm.frames.last().copied() else {
            vm.handle_stack.truncate(first);
            return Step::Unhandled;
        };
        let collects = frame.flags() & FRAME_COLLECTS;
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
                if vm.handle_stack.try_reserve(1).is_err() {
                    return raise_follow(vm, frame, first, range_error());
                }
                vm.handle_stack.push(value);
            }
            Ok(ControlFlow::Break(Step::Item(None))) => {
                set_register(vm, frame, consumer.dest, Value::UNDEFINED);
                return Step::Running;
            }
            Ok(ControlFlow::Break(step)) => return step,
            Err(error) => return raise_follow(vm, frame, first, error),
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

/// Gives the `yield*` over an array a real iterator. Whatever is not a plain step looks for
/// methods on it, and a page may have added some to its prototype.
pub(super) fn open_array_delegate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    payload: u32,
) -> Result<(), JsError> {
    let (position, array) = {
        let data = vm.heap.generators.get_raw(payload);
        let Some(data) = data else {
            return Ok(());
        };
        let Some(position) = data.delegate().as_i32() else {
            return Ok(());
        };
        (position, data.next_fn())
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

/// Takes a step for the loop in the top frame, whose `IterStep` ends at `resume_pc`. Until it
/// is complete, an error has to look for its handler from there.
pub(super) fn step_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    resume_pc: u32,
) -> Result<Step, JsError> {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    step(vm, host, generator, Value::UNDEFINED, LOOP)
}

/// Runs a call of the original `next`. `window` is the register with the method, before the
/// receiver and the arguments. `None` leaves the call to the method.
#[inline(never)]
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
    caller.set_pc(resume_pc);
    let dest = window.checked_sub(caller.reg_base() as usize)? as u16;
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

/// Ends the generator in the top frame with the value it returns, if the frame is of this file.
/// `None` is for all others, whose return has nothing to do with this.
pub(crate) fn finish_generator(vm: &mut Vm, value: Value) -> Option<ReturnOutcome> {
    let top = vm.frames.last().copied();
    let frame = top.filter(|frame| runs_in_loop(*frame))?;
    if vm.open_upvals_top > frame.reg_base() {
        upvalue::close_upvalues(vm, frame.reg_base());
    }
    abandon_generator(vm, frame);
    crate::vm::call::pop_top_frame_fast(vm);
    if frame.has_flag(FRAME_IS_DELEGATE)
        && let Some(waiting) = vm.frames.last().copied()
    {
        set_register(vm, waiting, u16::from(frame.ret_dst() as u8), value);
        return Some(ReturnOutcome::Resumed);
    }
    Some(match deliver(vm, frame, value, true) {
        ExtOutcome::Unhandled => ReturnOutcome::Invoked(value),
        _ => ReturnOutcome::Resumed,
    })
}

/// Ends the generator of a frame that is about to be removed for good. An error that leaves
/// the body does this too, and later calls of `next` then find nothing to run.
pub(crate) fn abandon_generator(vm: &mut Vm, frame: CallFrame) {
    if runs_in_loop(frame)
        && let Some(payload) = payload_of_opt(vm, frame)
    {
        complete_generator(vm, payload);
    }
}

/// Allocates a `Generator` object for an inline `yield*` delegate frame on first suspension.
/// Keeps non-yielding delegated generators free of heap and arena allocations.
#[cold]
#[inline(never)]
fn materialize_generator(vm: &mut Vm, frame: CallFrame, slot: usize) {
    let shared = vm.intrinsics.generator.proto;
    let proto = shared
        .and_then(|s| create::plain_proto_for(vm, frame.closure(), s))
        .or(shared)
        .or(vm.intrinsics.object_proto);
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.proto = proto;
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let payload = vm.heap.generators.alloc_raw(GeneratorData {
        state: GeneratorState::Executing,
        argc: frame.argc(),
        closure: Some(frame.closure()),
        ..GeneratorData::default()
    });
    vm.heap.set_payload(id, u64::from(payload));
    if let Some(reg) = vm.regs.get_mut(slot) {
        *reg = Value::from_object(id);
    }
}

#[inline(always)]
fn ensure_materialized(vm: &mut Vm, frame: CallFrame) {
    let slot = (frame.reg_base() as usize).wrapping_sub(1);
    if !vm.regs.get(slot).is_some_and(|v| v.is_object()) {
        materialize_generator(vm, frame, slot);
    }
}

/// Takes a step for native code. It gets the values from the handle stack, because a nested
/// loop only returns something when its first frame ends.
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

/// Takes a step for a built-in that runs code of the page between two values. The result is
/// that of `advance_builtin`.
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

/// Appends all values that `generator` still yields, and roots them for the caller. False
/// means that it waits for an iterator of the page, which has to be called for the next one.
pub(super) fn collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    generator: ObjectId,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    const KEPT: usize = 1024;
    let first = vm.handle_stack.len();
    let step = match step_nested(vm, host, generator, FRAME_COLLECTS) {
        Ok(step) => step,
        Err(error) => {
            vm.handle_stack.truncate(first);
            return Err(error);
        }
    };
    let added = vm.handle_stack.len() - first;
    let copied = collect_handles(vm, first, added, out);
    vm.handle_stack.truncate(first);
    if vm.handle_stack.capacity() > KEPT {
        vm.handle_stack.shrink_to(KEPT);
    }
    copied?;
    // Only a generator that ran can be asked for its state. Any other object may be here with
    // a borrowed `next`, and the call of that has to throw.
    Ok(match step {
        Step::Running => has_ended(vm, generator),
        step => matches!(step, Step::Item(None)),
    })
}

fn collect_handles(
    vm: &mut Vm,
    first: usize,
    added: usize,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    out.try_reserve(added).map_err(|_| range_error())?;
    for index in first..first + added {
        let value = vm.handle_stack[index];
        vm.root_temp(value);
        out.push(value);
    }
    Ok(())
}

#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod tests;
