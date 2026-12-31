// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions. Many never wait, and those run like any other function: only an `await`
//! makes a record for the registers, and the promise is created when somebody can get it.

use super::resume::{close_captured, reopen_captured, write_resume_value};
use super::*;
use crate::builtins::promise::{
    enqueue_reaction, new_promise, new_resolved_promise, reject_promise, resolve_intrinsic,
    resolve_promise, settle_fulfilled_inline, wait_for,
};
use crate::builtins::with_roots;
use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::heap::promise::{PROMISE_INLINE_AWAIT, PROMISE_INLINE_FULFILLED, PROMISE_INLINE_PENDING};
use crate::heap::{FLAG_CLEAN, Reaction};
use crate::vm::call::{
    pop_frame_cleanup, pop_frame_for_unwind, pop_top_frame_fast, push_generator_end,
    push_invoke_frame, push_suspended,
};
use crate::vm::ext::error_outcome;
use crate::vm::exception::raise_throw;
use crate::vm::frame::{
    CLEAR_ON_RETURN, FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_ASYNC, FRAME_IS_INVOKE,
    PendingCompletion,
};
use crate::vm::{NativeCallGuard, VmRunGuard, caught_value};

pub(super) const FOR_AWAIT_SUSPEND: u32 = 1 << 25;
const HANDOFF_PLAIN_SUSPEND: u32 = 1 << 26;

mod cold;
use cold::{
    fail_not_waiting, finish, finish_settled, resume_async_fn_turn, settle_failure,
    settle_stack_overflow, unpark_push_slow,
};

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

fn store_promise_result(vm: &mut Vm, ret_dst: u16, promise: ObjectId) {
    if let Some(caller) = vm.frames.last()
        && ret_dst != crate::vm::frame::NO_RESULT
    {
        let dst = caller.reg_base() as usize + usize::from(ret_dst);
        if let Some(slot) = vm.regs.get_mut(dst) {
            *slot = Value::from_object(promise);
        }
    }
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
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(FRAME_IS_ASYNC))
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
            let chunk = frame.chunk();
            let in_use_count = if in_use != 0 {
                usize::from(in_use)
            } else {
                vm.chunk_body(chunk)
                    .map_or(0, |body| usize::from(body.max_regs))
            };
            return park_inline_async(
                vm,
                host,
                usize::from(source_reg),
                dest_reg,
                in_use_count,
                None,
            );
        }
    }
    vm.await_suspend =
        (1 << 24) | (u32::from(in_use) << 16) | (u32::from(dest_reg) << 8) | u32::from(source_reg);
    ExtOutcome::Unhandled
}

#[inline(never)]
fn is_plain_handoff_object(vm: &mut Vm, id: ObjectId) -> bool {
    vm.heap.kind_of(id) != ObjectKind::Promise
        && crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|then| !then.is_object())
}

#[inline(always)]
fn can_clear_slot(vm: &Vm, reg_base: u32, slot: usize) -> bool {
    vm.open_upvals_top <= reg_base || vm.open_for_slot.get(slot).is_none_or(Option::is_none)
}

#[inline(always)]
fn clear_dead_regs(vm: &mut Vm, reg_base: u32, from: usize, end: usize) {
    if vm.open_upvals_top <= reg_base {
        if let Some(tail) = vm.regs.get_mut(from..end) {
            tail.fill(Value::UNDEFINED);
        }
        return;
    }
    for slot in from..end {
        if vm.open_for_slot.get(slot).is_none_or(Option::is_none)
            && let Some(cell) = vm.regs.get_mut(slot)
        {
            *cell = Value::UNDEFINED;
        }
    }
}

/// Continues a resumed async frame in place when no other microtask is queued.
/// Handles primitives and plain fulfilled promises without parking or leaving `run_u32`.
#[inline(never)]
pub(crate) fn try_solo_await(vm: &mut Vm, word: u32, payload: u32) -> Option<i32> {
    let (await_depth, await_steps) = vm.await_fast();
    if await_steps == 0
        || vm.frames.len() as u32 != await_depth
        || !vm.microtasks.is_empty()
        || vm.heap.call_limit() == 0
        || vm.is_terminated()
        || vm.pending_error.is_some()
        || (vm.fuel != u64::MAX && vm.fuel <= 1)
    {
        return None;
    }
    let frame = *vm.frames.last()?;
    let reg_base = frame.reg_base();
    let base = reg_base as usize;
    let reg_end = frame.reg_end() as usize;
    let source = usize::from(payload as u8);
    let dest = usize::from(decode_bx(word) as u8);
    let in_use = usize::from((payload >> 8) as u8);
    let value = *vm.regs.get(base + source)?;
    let resolved = if !value.is_object() {
        value
    } else {
        let id = value.as_object()?;
        let proto = vm.intrinsics.promise.proto?;
        if !crate::builtins::promise::protocol_is_intact(vm) {
            return None;
        }
        let index = id.raw() as usize;
        let cells = vm.heap.cells.get(index..index + 2)?;
        let [first, second] = [cells[0], cells[1]];
        let expected = u64::from(crate::value::ShapeId::EMPTY.0) | (u64::from(proto.raw()) << 32);
        if first[0] != expected
            || ((second[1] >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8()
            || (second[1] >> 32) as u32 != PROMISE_INLINE_FULFILLED
        {
            return None;
        }
        Value::from_bits(second[0])
    };
    if vm.fuel != u64::MAX {
        vm.fuel -= 1;
    }
    if let Some(pools) = vm.async_pools.as_deref_mut() {
        pools.await_fast_steps -= 1;
    }
    if source != dest
        && can_clear_slot(vm, reg_base, base + source)
        && let Some(slot) = vm.regs.get_mut(base + source)
    {
        *slot = Value::UNDEFINED;
    }
    if in_use != 0 {
        let clear_from = base + in_use;
        if clear_from < reg_end {
            clear_dead_regs(vm, reg_base, clear_from, reg_end);
        }
    }
    if let Some(slot) = vm.regs.get_mut(base + dest) {
        *slot = resolved;
    }
    Some(2)
}

/// Hands an inline async `throw` straight to a solo caller's `try { await … } catch`.
/// Skips allocating an unobserved rejected promise when no other microtask is queued.
#[inline(never)]
pub(crate) fn try_solo_async_throw(vm: &mut Vm, value: Value) -> Option<core::num::NonZeroI32> {
    let (await_depth, await_steps) = vm.await_fast();
    if await_steps == 0
        || !vm.microtasks.is_empty()
        || vm.heap.call_limit() == 0
        || vm.is_terminated()
        || vm.pending_error.is_some()
        || (vm.fuel != u64::MAX && vm.fuel <= 1)
        || vm.parked_gen.is_some()
    {
        return None;
    }
    let callee_idx = vm.frames.len().checked_sub(1)?;
    if callee_idx as u32 != await_depth {
        return None;
    }
    let caller_idx = callee_idx.checked_sub(1)?;
    let callee = vm.frames[callee_idx];
    const CALLEE_MASK: u16 = FRAME_IS_ASYNC
        | FRAME_IS_INVOKE
        | FRAME_HAS_COLD
        | FRAME_HAS_PARKED
        | FRAME_IS_GENERATOR
        | crate::vm::frame::FRAME_IS_ENTRY
        | crate::vm::frame::FRAME_IS_TRAP;
    if callee.flags() & CALLEE_MASK != FRAME_IS_ASYNC {
        return None;
    }
    let ret_dst = callee.ret_dst();
    if ret_dst > u16::from(u8::MAX) {
        return None;
    }
    let caller = vm.frames[caller_idx];
    const CALLER_MASK: u16 =
        FRAME_IS_ASYNC | FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_HAS_PARKED;
    if caller.flags() & CALLER_MASK != (FRAME_IS_ASYNC | FRAME_IS_INVOKE) {
        return None;
    }
    if !crate::builtins::promise::protocol_is_intact(vm) {
        return None;
    }
    let await_pc = caller.pc();
    let caller_body = vm.chunks.get(caller.chunk())?.as_resident()?;
    let &[await_word, await_payload] = caller_body
        .code
        .get(await_pc as usize..await_pc as usize + 2)?
    else {
        return None;
    };
    let source_reg = await_payload as u8;
    if decode_op(await_word) != Opcode::Ext
        || decode_a(await_word) != ExtOp::Await as u8
        || u16::from(source_reg) != ret_dst
    {
        return None;
    }
    let handler = crate::vm::exception::find_catch_handler(caller_body, await_pc)?;
    let caller_base_u32 = caller.reg_base();
    let caller_base = caller_base_u32 as usize;
    let dst = caller_base + usize::from(ret_dst);
    let catch_slot = caller_base + usize::from(handler.catch_reg);
    if dst >= vm.regs.len() || catch_slot >= vm.regs.len() {
        return None;
    }
    if vm.open_upvals_top > callee.reg_base() {
        crate::vm::upvalue::close_upvalues(vm, callee.reg_base());
    }
    vm.frames.pop();
    if vm.fuel != u64::MAX {
        vm.fuel -= 1;
    }
    if let Some(pools) = vm.async_pools.as_deref_mut() {
        pools.await_fast_steps -= 1;
    }
    if can_clear_slot(vm, caller_base_u32, dst) {
        vm.regs[dst] = Value::UNDEFINED;
    }
    let in_use = usize::from((await_payload >> 8) as u8);
    if in_use != 0 {
        let clear_from = caller_base + in_use;
        let reg_end = caller.reg_end() as usize;
        if clear_from < reg_end {
            clear_dead_regs(vm, caller_base_u32, clear_from, reg_end);
        }
    }
    if vm.pending_throw.is_some() || vm.pending_error.is_some() || vm.pending_thrown_error.is_some()
    {
        vm.clear_pending();
    }
    vm.heap.strings.seal_tail();
    vm.regs[catch_slot] = value;
    vm.frames[caller_idx].set_pc(handler.handler_pc);
    core::num::NonZeroI32::new(crate::vm::ext::MOVED)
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
    let (caller_flags, pc, caller_body, base) = {
        let caller = vm.frames.last()?;
        (
            caller.flags(),
            caller.pc(),
            caller.body(),
            caller.reg_base(),
        )
    };
    const MASK: u16 = FRAME_IS_ASYNC | FRAME_IS_GENERATOR | crate::vm::frame::FRAME_HAS_PARKED;
    if caller_flags & MASK != FRAME_IS_ASYNC || caller_body == 0 {
        return None;
    }
    let plain_value = !value.is_object()
        || value
            .as_object()
            .is_some_and(|id| is_plain_handoff_object(vm, id));
    if !plain_value || !crate::builtins::promise::protocol_is_intact(vm) {
        return None;
    }
    let pc = pc as usize;
    // The popped callee just left `caller` on top, pinning its resident `ChunkBody`.
    // Reading `caller_body` via `active_chunk_body` avoids a chunk-table lookup per handoff.
    crate::vm::slot::set_active_body(caller_body);
    let body = crate::vm::dispatch_cold::active_chunk_body(vm);
    let Some(&[word, payload]) = body.code.get(pc..pc + 2) else {
        return None;
    };
    let max_regs = if caller_flags & FRAME_IS_INVOKE == 0 && (payload >> 8) as u8 == 0 {
        usize::from(body.max_regs)
    } else {
        0
    };
    let source_reg = payload as u8;
    if decode_op(word) != Opcode::Ext
        || decode_a(word) != ExtOp::Await as u8
        || u16::from(source_reg) != ret_dst
    {
        return None;
    }
    let dest_reg = decode_bx(word) as u8;
    let dst = base as usize + usize::from(ret_dst);
    if dst >= vm.regs.len() {
        return None;
    }
    let in_use = (payload >> 8) as u8;
    if caller_flags & FRAME_IS_INVOKE != 0 {
        let (await_depth, await_steps) = vm.await_fast();
        if await_steps != 0
            && vm.frames.len() as u32 == await_depth
            && vm.microtasks.is_empty()
            && vm.heap.call_limit() != 0
            && !vm.is_terminated()
            && vm.pending_error.is_none()
            && (vm.fuel == u64::MAX || vm.fuel > 1)
        {
            if vm.fuel != u64::MAX {
                vm.fuel -= 1;
            }
            if let Some(pools) = vm.async_pools.as_deref_mut() {
                pools.await_fast_steps -= 1;
            }
            vm.regs[dst] = Value::UNDEFINED;
            let reg_end = vm.frames.last().map_or(0, |f| f.reg_end() as usize);
            let in_use_usize = usize::from(in_use);
            if in_use_usize != 0 {
                let clear_from = base as usize + in_use_usize;
                if clear_from < reg_end {
                    clear_dead_regs(vm, base, clear_from, reg_end);
                }
            }
            if let Some(slot) = vm.regs.get_mut(base as usize + usize::from(dest_reg)) {
                *slot = value;
            }
            if let Some(top) = vm.frames.last_mut() {
                top.set_pc(pc as u32 + 2);
            }
            return Some(crate::vm::ReturnOutcome::Resumed);
        }
        vm.regs[dst] = Value::UNDEFINED;
        if let Some(top) = vm.frames.last_mut() {
            top.set_pc(pc as u32 + 2);
        }
        vm.await_suspend = HANDOFF_PLAIN_SUSPEND
            | (1 << 24)
            | (u32::from(in_use) << 16)
            | (u32::from(dest_reg) << 8)
            | u32::from(source_reg);
        return Some(crate::vm::ReturnOutcome::Invoked(value));
    }
    if let Some(top) = vm.frames.last_mut() {
        top.set_pc(pc as u32 + 2);
    }
    let in_use = if in_use != 0 {
        usize::from(in_use)
    } else {
        max_regs
    };
    park_inline_async(
        vm,
        host,
        usize::from(source_reg),
        dest_reg,
        in_use,
        Some(value),
    );
    Some(crate::vm::ReturnOutcome::Resumed)
}

// Checked inline in `return_value` so non-async returns skip the call and async returns
// avoid returning `Option<ReturnOutcome>` through the shadow stack.
#[inline(always)]
pub(crate) fn finish_inline_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<crate::vm::ReturnOutcome> {
    let frame = vm.frames.last()?;
    if frame.flags() & (FRAME_IS_ASYNC | FRAME_IS_INVOKE) != FRAME_IS_ASYNC {
        return None;
    }
    Some(finish_inline_async_inner(vm, host, value))
}

#[inline(never)]
fn finish_inline_async_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut value: Value,
) -> crate::vm::ReturnOutcome {
    let Some(frame_index) = vm.frames.len().checked_sub(1) else {
        return crate::vm::ReturnOutcome::Finished(value);
    };
    let packed = vm.frames[frame_index].base_ret_flags();
    let reg_base = packed as u32;
    let ret_dst = (packed >> 32) as u16;
    let flags = (packed >> 48) as u16;
    if flags & FRAME_HAS_COLD != 0
        && let Some(PendingCompletion::Return(returned)) =
            crate::vm::exception::take_pending_completion(vm, frame_index)
    {
        value = returned;
    }
    if vm.open_upvals_top > reg_base {
        crate::vm::upvalue::close_upvalues(vm, reg_base);
    }
    if vm.parked_gen.is_some()
        || flags & (FRAME_HAS_COLD | FRAME_HAS_PARKED) != 0
        || ret_dst & CLEAR_ON_RETURN != 0
    {
        let frame = vm.frames[frame_index];
        pop_frame_cleanup(vm, frame);
    } else {
        vm.frames.pop();
    }
    if let Some(outcome) = try_handoff_to_await(vm, host, ret_dst, value) {
        return outcome;
    }
    finish_inline_promise(vm, host, ret_dst, value);
    crate::vm::ReturnOutcome::Resumed
}

#[inline(never)]
fn finish_inline_promise(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ret_dst: u16, value: Value) {
    let promise = new_resolved_promise(vm, host, value);
    store_promise_result(vm, ret_dst, promise);
}

/// Takes the error that ended the loop. A frame whose code could not be loaded is still
/// there then, and nothing else would remove it.
fn failure(vm: &mut Vm, callers: usize) -> Turn {
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
    if vm.is_terminated() {
        vm.pending_throw = None;
        return Turn::Throw(Value::UNDEFINED);
    }
    let thrown = vm.pending_throw.take();
    if let Some(error) = vm.pending_error.take() {
        return Turn::Throw(caught_value(vm, &error));
    }
    vm.clear_pending_thrown();
    Turn::Throw(thrown.unwrap_or_default())
}

/// Runs bytecode until it returns or suspends, with the packed suspend request.
fn run_until_suspend(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> (Value, u32) {
    let value = loop {
        if let RunStep::Return(value) = vm.run_bytecode(host) {
            break value;
        }
    };
    (value, core::mem::replace(&mut vm.await_suspend, 0))
}

/// Runs the top frame until the function ends or waits. `callers` is the number of frames
/// below it, so one more than that afterwards means that it waits.
fn run(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callers: usize, task: Option<Task>) -> Turn {
    let (value, packed) = run_until_suspend(vm, host);
    if vm.has_failure() {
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
        Some(waiting) => {
            let handoff = if packed & HANDOFF_PLAIN_SUSPEND != 0 {
                Some(value)
            } else {
                None
            };
            park(vm, frame, &waiting, task, handoff)
        }
        None => failure(vm, callers),
    }
}

#[inline(never)]
fn alloc_task(vm: &mut Vm) -> Task {
    let mut saved = alloc::vec::Vec::new();
    if let Some(pools) = vm.async_pools.as_deref_mut() {
        #[cfg(not(feature = "gc_zeal"))]
        if let Some(record) = pools.record_pool.pop() {
            let promise = new_promise(vm);
            return Task { record, promise };
        }
        if let Some(buf) = pools.saved_reg_pool.pop() {
            saved = buf;
        }
    }
    let promise = new_promise(vm);
    vm.root_temp(Value::from_object(promise));
    let index = vm.heap.generators.alloc_raw(GeneratorData {
        saved,
        ..GeneratorData::default()
    });
    #[cfg(not(feature = "gc_zeal"))]
    let record =
        vm.heap
            .alloc_class0_payload_fast(ObjectKind::Generator, None, u64::from(index), 0);
    #[cfg(feature = "gc_zeal")]
    let record = {
        let mut header = ObjHeader::new(ObjectKind::Generator);
        header.payload = u64::from(index);
        vm.rooted_alloc_object(SlabClass::Class0, header)
    };
    vm.root_temp(Value::from_object(record));
    Task { record, promise }
}

#[inline(always)]
fn recycle_or_complete_record(vm: &mut Vm, record: ObjectId) {
    let index = vm.heap.kind_payload_of(record).1;
    #[cfg(not(feature = "gc_zeal"))]
    {
        let can_pool = vm
            .async_pools
            .as_deref()
            .is_none_or(|pools| pools.record_pool.len() < 16);
        let mut pooled = false;
        if can_pool
            && let Some(data) = vm.heap.generators.slot_mut(index)
            && data.extra.is_none()
            && data.saved.capacity() <= 32
        {
            data.saved.clear();
            data.closure = None;
            data.flags = 0;
            data.saved_stale = true;
            data.state = GeneratorState::Completed;
            pooled = true;
        }
        if pooled {
            vm.async_pools_mut().record_pool.push(record);
            return;
        }
    }
    let recycled = if let Some(mut data) = vm.heap.generators.get_raw_mut_removing(index) {
        let buf = core::mem::take(&mut data.saved);
        *data = GeneratorData {
            state: GeneratorState::Completed,
            ..GeneratorData::default()
        };
        Some(buf)
    } else {
        None
    };
    if let Some(mut buf) = recycled
        && buf.capacity() > 0
        && buf.capacity() <= 32
        && vm
            .async_pools
            .as_deref()
            .is_none_or(|pools| pools.saved_reg_pool.len() < 32)
    {
        buf.clear();
        vm.async_pools_mut().saved_reg_pool.push(buf);
    }
}

/// Releases pooled async records once a drain empties so idle frames hold no arena bytes.
/// Small saved register buffers move into `saved_reg_pool` for reuse on later awaits.
pub(crate) fn clear_async_record_pool(vm: &mut Vm) {
    while let Some(record) = vm
        .async_pools
        .as_deref_mut()
        .and_then(|pools| pools.record_pool.pop())
    {
        let index = vm.heap.kind_payload_of(record).1;
        let recycled = if let Some(mut data) = vm.heap.generators.get_raw_mut_removing(index) {
            let buf = core::mem::take(&mut data.saved);
            *data = GeneratorData {
                state: GeneratorState::Completed,
                ..GeneratorData::default()
            };
            Some(buf)
        } else {
            None
        };
        if let Some(mut buf) = recycled
            && buf.capacity() > 0
            && buf.capacity() <= 32
            && vm
                .async_pools
                .as_deref()
                .is_none_or(|pools| pools.saved_reg_pool.len() < 32)
        {
            buf.clear();
            vm.async_pools_mut().saved_reg_pool.push(buf);
        }
    }
}

#[inline(always)]
fn subscribe_await(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    operand: Value,
    record: ObjectId,
    promise: ObjectId,
) {
    let reaction = Reaction::Await {
        frame: record,
        promise,
    };
    if !operand.is_object() {
        enqueue_reaction(vm, host, reaction, Ok(operand));
        return;
    }
    if let Some(op_id) = operand.as_object() {
        let idx = op_id.raw() as usize + 1;
        if let Some([payload, word]) = vm.heap.cells.get(idx).copied()
            && ((word >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
        {
            let tag = (word >> 32) as u32;
            if tag == PROMISE_INLINE_FULFILLED {
                enqueue_reaction(vm, host, reaction, Ok(Value::from_bits(payload)));
                return;
            }
            if tag == PROMISE_INLINE_PENDING {
                if word & u64::from(FLAG_CLEAN) != 0 {
                    vm.heap.record_write(op_id);
                }
                let new_payload = u64::from(record.raw()) | (u64::from(promise.raw()) << 32);
                let new_word = (word & 0xFFFF_FFFF & !u64::from(FLAG_CLEAN))
                    | (u64::from(PROMISE_INLINE_AWAIT) << 32);
                if let Some(cell) = vm.heap.cells.get_mut(idx) {
                    *cell = [new_payload, new_word];
                }
                return;
            }
        }
    }
    if operand.is_gc_managed() {
        vm.root_temp(operand);
    }
    wait_for(vm, host, operand, reaction);
}

#[inline(never)]
fn park_inline_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: usize,
    dest: u8,
    in_use: usize,
    handoff: Option<Value>,
) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Caught;
    };
    let ret_dst = frame.ret_dst();
    #[cfg(not(feature = "gc_zeal"))]
    let promise = {
        let base = frame.reg_base() as usize;
        let operand = match handoff {
            Some(value) => value,
            None => vm
                .regs
                .get_mut(base + source)
                .map(core::mem::take)
                .unwrap_or_default(),
        };
        let root_base = vm.heap.roots.len();
        if operand.is_gc_managed() {
            vm.root_temp(operand);
        }
        let task = alloc_task(vm);
        vm.root_temp(Value::from_object(task.record));
        vm.root_temp(Value::from_object(task.promise));
        let end = (base + in_use).min(frame.reg_end() as usize);
        let index = vm.heap.kind_payload_of(task.record).1;
        let captures = vm.open_upvals_top > frame.reg_base();
        save_async_frame(
            vm,
            index,
            base,
            end,
            frame.closure(),
            frame.pc(),
            frame.argc(),
            u16::from(dest),
            true,
        );
        if captures {
            close_captured(vm, index, 0, frame.reg_base());
        }
        pop_top_frame_fast(vm);
        if handoff.is_some() {
            enqueue_reaction(
                vm,
                host,
                Reaction::Await {
                    frame: task.record,
                    promise: task.promise,
                },
                Ok(operand),
            );
        } else {
            subscribe_await(vm, host, operand, task.record, task.promise);
        }
        vm.heap.roots.truncate(root_base);
        task.promise
    };
    #[cfg(feature = "gc_zeal")]
    let promise = {
        let waiting = Waiting {
            source,
            dest,
            in_use,
        };
        let Ok(promise) = with_roots(vm, |vm| {
            let Turn::Wait(Task { record, promise }, operand) =
                park(vm, frame, &waiting, None, handoff)
            else {
                unreachable!();
            };
            let reaction = Reaction::Await {
                frame: record,
                promise,
            };
            if handoff.is_some() || !operand.is_object() {
                enqueue_reaction(vm, host, reaction, Ok(operand));
            } else {
                wait_for(vm, host, operand, reaction);
            }
            Ok(promise)
        }) else {
            unreachable!();
        };
        promise
    };
    store_promise_result(vm, ret_dst, promise);
    ExtOutcome::Caught
}

#[inline(never)]
pub(super) fn park_for_await_inline(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iter_reg: usize,
    reg: u16,
) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Caught;
    };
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
    if vm.is_terminated() {
        let _ = crate::vm::exception::unwind_terminated(vm);
        return ExtOutcome::Unhandled;
    }
    store_promise_result(vm, ret_dst, promise);
    ExtOutcome::Caught
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn save_async_frame(
    vm: &mut Vm,
    index: u32,
    base: usize,
    end: usize,
    closure: ObjectId,
    pc: u32,
    argc: u16,
    reg: u16,
    round_up: bool,
) {
    let registers = &vm.regs[base..end];
    let count = registers.len();
    let mut need_grow = false;
    let mut mark_write = false;
    if let Some(data) = vm.heap.generators.slot_mut(index) {
        if data.saved.capacity() >= count {
            mark_write = super::resume::set_position(data, closure, pc, argc, reg);
            let cur = data.saved.len();
            if count < cur {
                data.saved.truncate(count);
            } else if count > cur {
                data.saved.resize(count, Value::UNDEFINED);
            }
            mark_write |= super::resume::copy_values(registers, &mut data.saved);
            data.saved_stale = false;
        } else {
            need_grow = true;
        }
    }
    if need_grow {
        park_grow_saved(vm, index, base, end, closure, pc, argc, reg, round_up);
    } else if mark_write {
        vm.heap.generators.note_write(index);
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn park_grow_saved(
    vm: &mut Vm,
    index: u32,
    base: usize,
    end: usize,
    closure: ObjectId,
    pc: u32,
    argc: u16,
    reg: u16,
    round_up: bool,
) {
    let registers = &vm.regs[base..end];
    // Later waits often need a few registers more than earlier ones.
    // The spare room saves most of them from moving the list again.
    let needed = if round_up {
        registers.len().next_multiple_of(4)
    } else {
        registers.len()
    };
    let mut mark_write = false;
    vm.heap.generators.mutate_bytes(index, |data| {
        let before_cap = data.saved.capacity();
        mark_write = super::resume::set_position(data, closure, pc, argc, reg);
        data.saved.clear();
        if before_cap < needed {
            data.saved.reserve_exact(needed);
        }
        data.saved.resize(registers.len(), Value::UNDEFINED);
        mark_write |= super::resume::copy_values(registers, &mut data.saved);
        data.saved_stale = false;
        let after_cap = data.saved.capacity();
        let delta = (after_cap != before_cap).then_some((
            before_cap * size_of::<Value>(),
            after_cap * size_of::<Value>(),
        ));
        ((), delta)
    });
    if mark_write {
        vm.heap.generators.note_write(index);
    }
}

fn save_waiting_frame(
    vm: &mut Vm,
    frame: CallFrame,
    task: Option<Task>,
    end: usize,
    reg: u16,
    round_up: bool,
) -> Task {
    // Creating the record can collect garbage. The frame still has all registers then, and once
    // it is gone nothing here allocates an object.
    let task = task.unwrap_or_else(|| alloc_task(vm));
    let index = vm.heap.kind_payload_of(task.record).1;
    let base = frame.reg_base() as usize;
    let captures = vm.open_upvals_top > frame.reg_base();
    save_async_frame(
        vm,
        index,
        base,
        end,
        frame.closure(),
        frame.pc(),
        frame.argc(),
        reg,
        round_up,
    );
    if captures {
        close_captured(vm, index, 0, frame.reg_base());
    }
    pop_top_frame_fast(vm);
    task
}

/// Moves the registers of a waiting function to its record and removes the frame. Registers
/// that the instruction does not list hold leftovers, which must not stay alive that long.
#[inline(always)]
fn park(
    vm: &mut Vm,
    frame: CallFrame,
    waiting: &Waiting,
    task: Option<Task>,
    handoff: Option<Value>,
) -> Turn {
    let base = frame.reg_base() as usize;
    let operand = match handoff {
        Some(value) => value,
        None => vm
            .regs
            .get_mut(base + waiting.source)
            .map(core::mem::take)
            .unwrap_or_default(),
    };
    vm.root_temp(operand);
    let end = (base + waiting.in_use).min(frame.reg_end() as usize);
    let task = save_waiting_frame(vm, frame, task, end, u16::from(waiting.dest), true);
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
    let end = (frame.reg_end() as usize).min(vm.regs.len());
    let task = save_waiting_frame(vm, frame, task, end, reg, false);
    Turn::ForAwait(task, inner_id)
}

fn unpark(vm: &mut Vm, index: u32) -> Option<u64> {
    if vm.parked_gen.is_some() {
        crate::vm::iter::spill_parked(vm);
    }
    let position = vm
        .heap
        .generators
        .get_raw(index)
        .filter(|data| data.state == GeneratorState::SuspendedYield)
        .and_then(|data| Some((data.closure?, data.pc, data.argc, data.reg)));
    let Some((closure, pc, argc, dest)) = position else {
        return fail_not_waiting(vm);
    };
    let base = vm.register_top();
    let flags = FRAME_IS_INVOKE | FRAME_IS_GUARDED | FRAME_IS_ASYNC;
    let reg_end = match push_generator_end(vm, closure, base, pc, argc, flags) {
        Some(end) => end,
        None => unpark_push_slow(vm, closure, base, pc, argc, flags)?,
    };
    let mut captures = false;
    if let Some(data) = vm.heap.generators.slot_mut(index) {
        let registers = &mut vm.regs[base..reg_end as usize];
        let count = data.saved.len().min(registers.len());
        let _ = super::resume::copy_values(&data.saved[..count], &mut registers[..count]);
        if count < registers.len() {
            registers[count..].fill(Value::UNDEFINED);
        }
        if data.saved.len() > count {
            data.saved.truncate(count);
        }
        data.saved_stale = true;
        data.state = GeneratorState::Executing;
        captures = data.has_upvalues();
    }
    if captures {
        reopen_captured(vm, index, base);
    }
    Some((base as u64) | (u64::from(dest) << 32))
}

#[cold]
#[inline(never)]
fn resume_async_fn_unguarded(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    promise: ObjectId,
    outcome: Result<Value, Value>,
) {
    let task = Some(Task { record, promise });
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

#[cold]
#[inline(never)]
#[optimize(size)]
fn unpark_error(vm: &mut Vm) -> JsError {
    vm.pending_error
        .take()
        .unwrap_or_else(|| internal_error("async function is not waiting"))
}

#[cold]
#[inline(never)]
fn settle_unpark_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, task: Task) {
    let error = unpark_error(vm);
    let reason = caught_value(vm, &error);
    finish_settled(vm, host, Some(task), Err(reason));
}

#[cold]
#[inline(never)]
fn inject_throw(vm: &mut Vm, reason: Value) -> bool {
    let after = vm.frames.last().map_or(0, |frame| frame.pc());
    let thrown = raise_throw(vm, after.saturating_sub(2), reason);
    !matches!(thrown, OpResult::Unhandled)
}

#[inline(never)]
fn resume_for_await(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, task: Task, packed: u32) {
    let iter_reg = usize::from(packed as u8);
    let reg = ((packed >> 8) & 0xFFFF) as u16;
    let Some(frame) = vm.frames.last().copied() else {
        let callers = vm.frames.len();
        settle_failure(vm, host, Some(task), callers);
        return;
    };
    match park_for_await(vm, frame, iter_reg, reg, Some(task)) {
        Turn::ForAwait(Task { record, promise }, inner) => {
            super::async_gen::step_for_await(
                vm,
                host,
                inner,
                Reaction::Await {
                    frame: record,
                    promise,
                },
                true,
            );
        }
        Turn::Throw(reason) => {
            finish_settled(vm, host, Some(task), Err(reason));
        }
        _ => unreachable!(),
    }
}

#[cold]
#[inline(never)]
fn waiting_at_top(vm: &mut Vm) -> Option<Waiting> {
    waiting_at(vm, *vm.frames.last()?)
}

/// Continues a function whose awaited promise settled. The job that calls this has opened
/// a root frame that holds everything in its reaction.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resume_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    promise: ObjectId,
    rejected: bool,
    result: Value,
    guarded: bool,
    fast_budget: usize,
) -> usize {
    if !guarded {
        let outcome = if rejected { Err(result) } else { Ok(result) };
        resume_async_fn_unguarded(vm, host, record, promise, outcome);
        return 0;
    }
    let task = Task { record, promise };
    if vm.frames.len() >= crate::vm::frame::MAX_CALL_DEPTH {
        settle_stack_overflow(vm, host, task);
        return 0;
    }
    let callers = vm.frames.len();
    let index = vm.heap.kind_payload_of(record).1;
    let (base, reg) = match unpark(vm, index) {
        Some(packed) => ((packed & 0xFFFF_FFFF) as usize, (packed >> 32) as u16),
        None => {
            settle_unpark_error(vm, host, task);
            return 0;
        }
    };
    if !rejected {
        let end = vm.regs.len();
        write_resume_value(&mut vm.regs, base, end, reg, result);
    } else if !inject_throw(vm, result) {
        settle_failure(vm, host, Some(task), callers);
        return 0;
    }
    // Guarded resumes run inside `with_microtask_drain`, which already holds
    // `with_active_frame_guard`, so skipping `ActiveFrameGuard` here is sound.
    let (prev_depth, prev_steps) = vm.await_fast();
    if fast_budget != 0 {
        vm.set_await_fast((callers + 1) as u32, fast_budget);
    } else {
        vm.set_await_fast(0, 0);
    }
    let value = loop {
        if let RunStep::Return(v) = vm.run_bytecode_unguarded(host) {
            break v;
        }
    };
    let extra = fast_budget.saturating_sub(vm.await_fast_steps());
    vm.set_await_fast(prev_depth, prev_steps);
    let packed = core::mem::replace(&mut vm.await_suspend, 0);
    if vm.has_failure() {
        settle_failure(vm, host, Some(task), callers);
        return extra;
    }
    if vm.frames.len() <= callers {
        if !value.is_object() && !vm.is_terminated() {
            recycle_or_complete_record(vm, record);
            settle_fulfilled_inline(vm, host, promise, value);
            return extra;
        }
        finish_settled(vm, host, Some(task), Ok(value));
        return extra;
    }
    if packed & FOR_AWAIT_SUSPEND != 0 {
        resume_for_await(vm, host, task, packed);
        return extra;
    }
    let Some((reg_base, reg_end, closure, pc, argc)) = vm.frames.last().map(|frame| {
        (
            frame.reg_base(),
            frame.reg_end(),
            frame.closure(),
            frame.pc(),
            frame.argc(),
        )
    }) else {
        settle_failure(vm, host, Some(task), callers);
        return extra;
    };
    let base = reg_base as usize;
    let (source, dest, in_use) = if (packed >> 16) as u8 != 0 {
        (
            usize::from(packed as u8),
            (packed >> 8) as u8,
            usize::from((packed >> 16) as u8),
        )
    } else {
        let Some(waiting) = waiting_at_top(vm) else {
            settle_failure(vm, host, Some(task), callers);
            return extra;
        };
        (waiting.source, waiting.dest, waiting.in_use)
    };
    let handoff = packed & HANDOFF_PLAIN_SUSPEND != 0;
    let operand = if handoff {
        value
    } else {
        vm.regs
            .get_mut(base + source)
            .map(core::mem::take)
            .unwrap_or_default()
    };
    let end = (base + in_use).min(reg_end as usize);
    save_async_frame(
        vm,
        index,
        base,
        end,
        closure,
        pc,
        argc,
        u16::from(dest),
        true,
    );
    if vm.open_upvals_top > reg_base {
        close_captured(vm, index, 0, reg_base);
    }
    pop_top_frame_fast(vm);
    if handoff {
        enqueue_reaction(
            vm,
            host,
            Reaction::Await {
                frame: record,
                promise,
            },
            Ok(operand),
        );
    } else {
        subscribe_await(vm, host, operand, record, promise);
    }
    extra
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
    let guard = NativeCallGuard::enter(vm).ok_or_else(stack_error)?;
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
        if let Some(error) = vm.terminated_error() {
            return Err(error);
        }
        let promise = finish(vm, host, None, turn, false);
        if let Some(error) = vm.terminated_error() {
            return Err(error);
        }
        Ok(Value::from_object(promise))
    })
}

#[cfg(test)]
#[path = "async_fn_tests.rs"]
mod tests;
