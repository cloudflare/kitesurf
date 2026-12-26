// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that a built-in calls once per element. A typical one is so short that checking
//! it before every call costs more than running it, so the built-in checks it once.

use smallvec::SmallVec;

use crate::builtins::function::FLAG_BOUND;
use crate::builtins::sort::{OrderStep, machine::ActiveSort};
use crate::builtins::to_num;
use crate::compiler::bytecode::Entry;
use crate::error::{ErrorKind, JsError};
use crate::heap::FLAG_CTOR;
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::frame::{
    FRAME_COLLECTS, FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY,
    FRAME_IS_GENERATOR, FRAME_IS_GUARDED, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH,
};
use super::super::{
    ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, RunStep, TIER_UP_BACK_EDGES, Vm, VmRunGuard,
};
use super::start::{Place, closure_parts, find_plain, pass, push, rewind_known, target_cached};
use super::{
    ERR_MAX_STACK, ERR_NO_CHUNK, body_of, closure_chunk, forward, pop_frame_for_unwind,
    push_invoke_frame,
};

#[path = "replace.rs"]
mod replace;
pub(crate) use replace::{ActiveReplace, replace_in_loop};
#[path = "revive.rs"]
mod revive;
pub(crate) use revive::{ActiveRevive, revive_in_loop, reviver_needs_no_context};

/// A function together with the receiver of all its calls. Built-ins get one from
/// `with_callback`, whose guard covers every call that is made with it.
pub(crate) struct Callback {
    callee: Value,
    this: Value,
    direct: Option<Direct>,
}

/// A function whose calls need a frame and nothing else. Generators, async functions, classes,
/// proxies and native functions do more, and leave each call to `call_value`.
pub(super) struct Direct {
    closure: ObjectId,
    chunk: ChunkId,
    pub(super) this: Value,
    pub(super) params: u16,
    pub(super) bound: SmallVec<[Value; 8]>,
}

/// What a function sees as `this`, if that is the same in every call. A sloppy function gets a
/// new wrapper of a primitive receiver each time, and `call_value` already creates those.
pub(super) fn constant_receiver(vm: &Vm, entry: Entry, this: Value) -> Option<Value> {
    if !entry.has(Entry::CONVERTS_THIS) || this.is_object() {
        return Some(this);
    }
    let global = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    this.is_nullish().then_some(global)
}

/// The error for a function that could be called before. The embedder may evict its code between
/// two calls, as no frame keeps it then.
#[cold]
pub(super) fn missing_code(vm: &mut Vm, callee: Value) -> JsError {
    let chunk = callee.as_object().and_then(|id| closure_chunk(vm, id));
    chunk
        .and_then(|chunk| body_of(vm, chunk).err())
        .unwrap_or_else(|| JsError::new(ErrorKind::InternalError, ERR_NO_CHUNK))
}

impl Direct {
    pub(super) fn new(vm: &mut Vm, callee: Value, this: Value) -> Option<Self> {
        let mut closure = callee.as_object()?;
        let mut this = this;
        let mut bound = SmallVec::new();
        if let Some(function) = forward::bound_function(vm, closure) {
            closure = function.target.as_object()?;
            this = function.this;
            bound = function.args;
        }
        let target = find_plain(vm, closure)?;
        Some(Self {
            closure,
            chunk: target.chunk,
            this: constant_receiver(vm, target.entry, this)?,
            params: target.entry.parameters() as u16,
            bound,
        })
    }

    /// Pushes a frame, and looks the function up again for each. That also finds out about code
    /// that is gone before there is a frame to clean up.
    #[inline(always)]
    pub(super) fn push<const N: usize>(
        &self,
        vm: &mut Vm,
        args: [Value; N],
        purpose: u16,
    ) -> Result<(), JsError> {
        if vm.frames.len() >= MAX_CALL_DEPTH {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        let Some(target) = find_plain(vm, self.closure) else {
            return Err(missing_code(vm, Value::from_object(self.closure)));
        };
        let base = vm.register_top();
        let place = Place {
            flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | purpose,
            ..Place::new(base, N)
        };
        push(vm, &target, place);
        pass(vm, base, self.this, args);
        Ok(())
    }

    /// Pushes a frame for bound arguments or a list of any length. Few functions get either, and
    /// all others would have to make room for the copy.
    #[inline(never)]
    fn push_list(&self, vm: &mut Vm, args: &[Value]) -> Result<(), JsError> {
        let mut all = self.bound.clone();
        all.extend_from_slice(args);
        push_invoke_frame(vm, self.closure, self.chunk, self.this, &all)
    }
}

impl Callback {
    /// Calls the function, for the same part of the budget as in `rounds`. Only what the caller
    /// still uses afterwards needs a root, because the function may drop the last reference.
    #[inline]
    pub(crate) fn call<const N: usize>(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: [Value; N],
    ) -> Result<Value, JsError> {
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        self.invoke(vm, host, args)
    }

    #[inline]
    fn invoke<const N: usize>(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: [Value; N],
    ) -> Result<Value, JsError> {
        let Some(direct) = &self.direct else {
            return vm.call_value(self.callee, self.this, &args, host);
        };
        vm.clear_pending_thrown();
        if direct.bound.is_empty() {
            direct.push(vm, args, 0)?;
        } else {
            direct.push_list(vm, &args)?;
        }
        run(vm, host)
    }

    /// Does the same for a replacer, which gets one argument for each group of its pattern. Most
    /// have at most two groups, and with a fixed number of arguments no call needs a bulk copy.
    pub(crate) fn call_all(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        match *args {
            [text, at, input] => self.call(vm, host, [text, at, input]),
            [text, one, at, input] => self.call(vm, host, [text, one, at, input]),
            [text, one, two, at, input] => self.call(vm, host, [text, one, two, at, input]),
            _ => self.call_long(vm, host, args),
        }
    }

    #[inline(never)]
    fn call_long(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let Some(direct) = &self.direct else {
            return vm.call_value(self.callee, self.this, args, host);
        };
        vm.clear_pending_thrown();
        direct.push_list(vm, args)?;
        run(vm, host)
    }

    /// Compares two values on the cold fallback path (bound, proxy, native, or exotic
    /// comparators) without keeping a `FRAME_IS_ROUND` frame alive across calls.
    #[cold]
    #[inline(never)]
    pub(crate) fn order_step(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        left: Value,
        right: Value,
        error: &mut Option<JsError>,
    ) -> OrderStep {
        if vm.fuel != u64::MAX
            && let Err(err) = charge_order_work(vm)
        {
            *error = Some(err);
            return OrderStep::Error;
        }
        let value = match self.invoke(vm, host, [left, right]) {
            Ok(value) => value,
            Err(err) => {
                *error = Some(err);
                return OrderStep::Error;
            }
        };
        if let Some(int) = value.as_i32() {
            return if int < 0 {
                OrderStep::Less
            } else {
                OrderStep::NotLess
            };
        }
        if value.is_f64() {
            return if value.as_f64_unchecked() < 0.0 {
                OrderStep::Less
            } else {
                OrderStep::NotLess
            };
        }
        match to_num(vm, host, value) {
            Ok(number) if number < 0.0 => OrderStep::Less,
            Ok(_) => OrderStep::NotLess,
            Err(err) => {
                *error = Some(err);
                OrderStep::Error
            }
        }
    }
}

#[cold]
#[inline(never)]
fn charge_order_work(vm: &mut Vm) -> Result<(), JsError> {
    vm.charge_work(super::super::ELEMENT_ACCESS_WORK)
}

#[inline(always)]
fn run(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let roots = vm.heap.roots.len();
    let result = vm.run_top_frame(host);
    vm.heap.roots.truncate(roots);
    result
}

/// Protects all calls of a loop the way `call_value` protects a single one: a panic leaves no
/// frame behind, and the calls count as one more level of native recursion.
pub(super) struct LoopGuard<'a> {
    pub(super) run: VmRunGuard<'a>,
    pub(super) entered: bool,
    pub(super) root_base: Option<usize>,
}

impl Drop for LoopGuard<'_> {
    fn drop(&mut self) {
        if let Some(base) = self.root_base {
            self.run.vm.exit_roots(base);
        }
        if self.entered {
            self.run.vm.leave_stack_guard(1);
        }
    }
}

/// Non-generic core of `with_callback` so callers do not each monomorphize the guard frame.
#[inline(never)]
fn with_callback_dyn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    body: &mut dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, &Callback) -> Result<(), JsError>,
) -> Result<(), JsError> {
    super::super::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let base = vm.enter_roots();
        vm.root_temp(callee);
        vm.root_temp(this);
        let direct = Direct::new(vm, callee, this).filter(|_| vm.enter_stack_guard(1));
        let entered = direct.is_some();
        let callers = vm.frames.len();
        let callback = Callback {
            callee,
            this,
            direct,
        };
        let mut guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered,
            root_base: Some(base),
        };
        let result = body(guard.run.vm, host, &callback);
        guard.run.armed = false;
        drop(guard);
        result
    })
}

/// Runs a loop that calls `callee` with the receiver `this`. When the stack is already full,
/// it is the first call that throws, so a loop without elements still succeeds.
#[inline(always)]
pub(crate) fn with_callback<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, &Callback) -> Result<T, JsError>,
) -> Result<T, JsError> {
    let mut body = Some(body);
    let mut out = None;
    with_callback_dyn(vm, host, callee, this, &mut |vm, host, callback| {
        if let Some(f) = body.take() {
            out = Some(f(vm, host, callback)?);
        }
        Ok(())
    })?;
    match out {
        Some(value) => Ok(value),
        None => unreachable!(),
    }
}

/// Holds one root frame, panic guard and stack-guard entry across a microtask drain.
/// Parking `vm` in the static slot once avoids swapping on every promise reaction.
pub(crate) fn with_microtask_drain<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, bool) -> Result<T, JsError>,
) -> Result<T, JsError> {
    super::super::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let base = vm.enter_roots();
        let guarded = vm.enter_stack_guard(1);
        let callers = vm.frames.len();
        let mut guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered: guarded,
            root_base: Some(base),
        };
        let result =
            super::super::slot::with_active_frame_guard(|| body(guard.run.vm, host, guarded));
        guard.run.armed = false;
        drop(guard);
        result
    })
}

/// Calls a plain reaction handler in the loop when the stack guard and cache allow it.
/// Anything else falls back to `call_value`, which reports the same errors.
#[inline]
pub(crate) fn call_reaction_handler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
    arg0: Value,
    guarded: bool,
) -> Result<Value, Value> {
    if guarded
        && vm.frames.len() < MAX_CALL_DEPTH
        && let Some((index, chunk, marks)) = closure_parts(vm, handler)
        && marks & (FLAG_CTOR | FLAG_BOUND) == 0
        && let Some(target) = target_cached(vm, handler, index, chunk, marks)
        && !target.entry.has(Entry::ASYNC_SYNC)
    {
        if vm.parked_gen.is_some() {
            super::super::iter::spill_parked(vm);
        }
        let this = if target.entry.has(Entry::CONVERTS_THIS) {
            vm.global_object
                .map_or(Value::UNDEFINED, Value::from_object)
        } else {
            Value::UNDEFINED
        };
        let base = vm.register_top();
        let place = Place {
            flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED,
            ..Place::new(base, 1)
        };
        let callers = vm.frames.len();
        push(vm, &target, place);
        pass(vm, base, this, [arg0]);
        return run_reaction_frame(vm, host, callers);
    }
    call_reaction_slow(vm, host, handler, arg0)
}

#[inline(always)]
fn run_reaction_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callers: usize,
) -> Result<Value, Value> {
    let roots = vm.heap.roots.len();
    loop {
        let step = vm.run_bytecode(host);
        vm.heap.roots.truncate(roots);
        let RunStep::Return(value) = step else {
            continue;
        };
        if vm.pending_error.is_some() || vm.pending_throw.is_some() {
            return Err(take_reaction_error(vm, callers));
        }
        if vm.pending_thrown_error.is_some() {
            vm.clear_pending_thrown();
        }
        return Ok(value);
    }
}

/// Calls a plain reaction handler while the caller already holds the active frame guard.
/// Skips the per-handler guard traffic and leaves root truncation to the caller.
#[inline(always)]
pub(crate) fn call_reaction_handler_slot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
    arg0: Value,
) -> Result<Value, Value> {
    if vm.frames.len() < MAX_CALL_DEPTH
        && let Some((index, chunk, marks)) = closure_parts(vm, handler)
        && marks & (FLAG_CTOR | FLAG_BOUND) == 0
        && let Some(target) = target_cached(vm, handler, index, chunk, marks)
        && !target.entry.has(Entry::ASYNC_SYNC)
    {
        if vm.parked_gen.is_some() {
            super::super::iter::spill_parked(vm);
        }
        let this = if target.entry.has(Entry::CONVERTS_THIS) {
            vm.global_object
                .map_or(Value::UNDEFINED, Value::from_object)
        } else {
            Value::UNDEFINED
        };
        let base = vm.register_top();
        let place = Place {
            flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED,
            ..Place::new(base, 1)
        };
        let callers = vm.frames.len();
        push(vm, &target, place);
        pass(vm, base, this, [arg0]);
        return run_reaction_frame_slot(vm, host, callers);
    }
    call_reaction_slow(vm, host, handler, arg0)
}

#[inline(always)]
fn run_reaction_frame_slot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callers: usize,
) -> Result<Value, Value> {
    loop {
        let step = vm.run_bytecode_unguarded(host);
        let RunStep::Return(value) = step else {
            continue;
        };
        if vm.pending_error.is_some() || vm.pending_throw.is_some() {
            return Err(take_reaction_error(vm, callers));
        }
        if vm.pending_thrown_error.is_some() {
            vm.clear_pending_thrown();
        }
        return Ok(value);
    }
}

#[cold]
#[inline(never)]
fn take_reaction_error(vm: &mut Vm, callers: usize) -> Value {
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
    let thrown = vm.pending_throw.take();
    if let Some(error) = vm.pending_error.take() {
        return crate::vm::caught_value(vm, &error);
    }
    vm.clear_pending_thrown();
    thrown.unwrap_or(Value::UNDEFINED)
}

#[cold]
#[inline(never)]
fn call_reaction_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
    arg0: Value,
) -> Result<Value, Value> {
    vm.call_value(Value::from_object(handler), Value::UNDEFINED, &[arg0], host)
        .map_err(|error| crate::vm::caught_value(vm, &error))
}

/// Outcome of finishing an invoked frame at `Return`. `Rewound` reuses the active
/// comparator frame in `run_u32` and jumps straight to PC 0 without leaving the loop.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InvokeReturn {
    Return,
    Rewound,
    Slow,
}

/// Drops the frame of a function that Rust has called, unless its return needs more work.
/// Active sort frames step their comparator machine in-loop and rewind directly to PC 0.
#[inline(always)]
pub(crate) fn finish_invoked(vm: &mut Vm, value: Value) -> InvokeReturn {
    const OTHER: u16 = FRAME_IS_ENTRY
        | FRAME_IS_GENERATOR
        | FRAME_IS_CONSTRUCT
        | FRAME_HAS_COLD
        | FRAME_HAS_PARKED;
    let Some(frame) = vm.frames.last() else {
        return InvokeReturn::Slow;
    };
    let (flags, reg_base) = (frame.flags(), frame.reg_base());
    if flags & (OTHER | FRAME_IS_INVOKE) != FRAME_IS_INVOKE || vm.open_upvals_top > reg_base {
        return InvokeReturn::Slow;
    }
    if flags & FRAME_IS_ROUND == 0 {
        vm.frames.pop();
        return InvokeReturn::Return;
    }
    if step_sort_fast(vm, reg_base, value) {
        InvokeReturn::Rewound
    } else {
        InvokeReturn::Return
    }
}

#[cold]
#[inline(never)]
fn clear_sort_extra(vm: &mut Vm, from: usize, to: usize) {
    if let Some(missing) = vm.regs.get_mut(from..to) {
        missing.fill(Value::UNDEFINED);
    }
}

#[cfg(test)]
fn rewind_sort_test_tail(vm: &mut Vm, from: usize) {
    let end = vm.frames.last().map_or(0, |frame| frame.reg_end() as usize);
    if let Some(unwritten) = vm.regs.get_mut(from..end) {
        unwritten.fill(Value::from_i32(-559_038_737));
    }
}

crate::vm::slot::slot_dispatch!(
    fn step_sort_fast -> (step_sort_fast_slot, step_sort_fast_slow, step_sort_fast_body)(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

#[inline(always)]
fn step_sort_fast_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    let base = reg_base as usize;
    let frames_len = vm.frames.len();
    let sort_matches = vm
        .active_sort
        .as_deref()
        .is_some_and(|sort| ((sort.frame_depth ^ frames_len) | (sort.reg_base ^ base)) == 0);
    if !sort_matches {
        if vm.active_replace.is_some() && replace::step_replace_fast(vm, reg_base, value) {
            return true;
        }
        if vm.active_revive.is_some() {
            return revive::step_revive_fast(vm, reg_base, value);
        }
        return false;
    }
    let less = if let Some(int) = value.as_i32() {
        int < 0
    } else if value.is_f64() {
        value.as_f64_unchecked() < 0.0
    } else {
        return false;
    };
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    if (rounds & (TIER_UP_BACK_EDGES - 1)) == 0 || vm.heap.call_limit() == 0 {
        return false;
    }
    let fuel = vm.fuel;
    if fuel <= 1 {
        return false;
    }
    let regs_len = vm.regs.len();
    let Some(sort) = vm.active_sort.as_deref_mut() else {
        return false;
    };
    let extra = usize::from(sort.extra_params);
    if base + 3 + extra > regs_len {
        return false;
    }
    let Some(slice) = vm.regs.get_mut(base + 1..base + 3) else {
        return false;
    };
    let Ok(pair) = <&mut [Value; 2]>::try_from(slice) else {
        return false;
    };
    if !sort.machine.step_into(less, pair) {
        return false;
    }
    vm.tier_up.rounds = rounds;
    if fuel != u64::MAX {
        let total = vm.work_remainder.wrapping_add(ELEMENT_ACCESS_WORK);
        vm.fuel = fuel - (total / NATIVE_WORK_PER_STEP);
        vm.work_remainder = total & (NATIVE_WORK_PER_STEP - 1);
    }
    if extra != 0 {
        clear_sort_extra(vm, base + 3, base + 3 + extra);
    }
    #[cfg(test)]
    rewind_sort_test_tail(vm, base + 3 + extra);
    true
}

struct ActiveSortGuard<'a> {
    vm: &'a mut Vm,
    saved: Option<Box<ActiveSort>>,
    callers: usize,
}

impl Drop for ActiveSortGuard<'_> {
    fn drop(&mut self) {
        while self.vm.frames.len() > self.callers {
            pop_frame_for_unwind(self.vm);
        }
        if let Some(saved) = self.saved.take() {
            self.vm.active_sort = Some(saved);
        } else if let Some(slot) = self.vm.active_sort.as_deref_mut() {
            slot.frame_depth = 0;
            slot.machine.release_buffers();
        }
    }
}

fn sync_sort_frame(vm: &mut Vm) {
    let reg_base = vm.top_reg_base();
    let frame_depth = vm.frames.len();
    if let Some(sort) = vm.active_sort.as_deref_mut() {
        sort.reg_base = reg_base;
        sort.frame_depth = frame_depth;
    }
}

#[cold]
#[inline(never)]
fn classify_sort_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    callers: usize,
) -> Result<bool, JsError> {
    if let Some(int) = value.as_i32() {
        return Ok(int < 0);
    }
    if value.is_f64() {
        return Ok(value.as_f64_unchecked() < 0.0);
    }
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = to_num(vm, host, value);
    vm.exit_roots(base);
    Ok(result? < 0.0)
}

fn run_sort_driver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    direct: &Direct,
    values: &mut Vec<Value>,
    callers: usize,
) -> Result<(), JsError> {
    let (mut active, saved) = match vm.active_sort.take() {
        Some(existing) if !existing.is_active() => (existing, None),
        other => (Box::new(ActiveSort::new()), other),
    };
    let input = core::mem::take(values);
    let Some((first_left, first_right)) = active.machine.start(input) else {
        *values = active.machine.take_values();
        vm.active_sort = saved.or(Some(active));
        return Ok(());
    };
    active.extra_params = direct.params.saturating_sub(2);
    vm.active_sort = Some(active);
    let guard = ActiveSortGuard { vm, saved, callers };

    if guard.vm.fuel != u64::MAX {
        charge_order_work(guard.vm)?;
    }
    direct.push(guard.vm, [first_left, first_right], FRAME_IS_ROUND)?;
    sync_sort_frame(guard.vm);

    let roots = guard.vm.heap.roots.len();
    loop {
        let step = guard.vm.run_bytecode(host);
        guard.vm.heap.roots.truncate(roots);
        let RunStep::Return(value) = step else {
            continue;
        };
        if guard.vm.pending_error.is_some() || guard.vm.pending_throw.is_some() {
            return Err(guard.vm.take_failure(host));
        }
        if guard.vm.pending_thrown_error.is_some() {
            guard.vm.clear_pending_thrown();
        }
        if guard
            .vm
            .active_sort
            .as_deref()
            .is_none_or(|sort| sort.machine.is_done())
        {
            break;
        }
        let less = classify_sort_slow(guard.vm, host, value, callers)?;
        guard.vm.safe_point(host);
        guard.vm.tier_up.rounds = guard.vm.tier_up.rounds.wrapping_add(1);
        let mut pair = [Value::UNDEFINED; 2];
        let has_next = guard
            .vm
            .active_sort
            .as_deref_mut()
            .is_some_and(|sort| sort.machine.step_into(less, &mut pair));
        if !has_next {
            break;
        }
        let [next_left, next_right] = pair;
        if guard.vm.fuel != u64::MAX {
            charge_order_work(guard.vm)?;
        }
        if guard.vm.frames.len() > callers {
            rewind_known(guard.vm, 2, usize::from(direct.params));
            let base = guard.vm.top_reg_base();
            if let Some([a, b]) = guard.vm.regs.get_mut(base + 1..base + 3) {
                *a = next_left;
                *b = next_right;
            }
        } else {
            direct.push(guard.vm, [next_left, next_right], FRAME_IS_ROUND)?;
            sync_sort_frame(guard.vm);
        }
    }
    if let Some(sort) = guard.vm.active_sort.as_deref_mut() {
        *values = sort.machine.take_values();
    }
    Ok(())
}

/// Runs a plain JS sort comparator inside `run_u32` via `ActiveSort`, returning `Ok(false)`
/// when the comparator needs the general `with_callback` path instead.
pub(crate) fn sort_in_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut Vec<Value>,
    comparator: Value,
) -> Result<bool, JsError> {
    super::super::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let Some(direct) =
            Direct::new(vm, comparator, Value::UNDEFINED).filter(|direct| direct.bound.is_empty())
        else {
            return Ok(false);
        };
        if !vm.enter_stack_guard(1) {
            return Ok(false);
        }
        let base_roots = vm.enter_roots();
        vm.root_temp(comparator);
        vm.root_temp(direct.this);
        let callers = vm.frames.len();
        let mut loop_guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered: true,
            root_base: Some(base_roots),
        };
        let result = run_sort_driver(loop_guard.run.vm, host, &direct, values, callers);
        loop_guard.run.armed = false;
        drop(loop_guard);
        result.map(|()| true)
    })
}

fn range_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid array length")
}

pub(crate) fn collect_js_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    let Some(direct) = Direct::new(vm, next, iterator) else {
        return Ok(false);
    };
    if !direct.bound.is_empty() || direct.params != 0 {
        return Ok(false);
    }
    super::super::slot::with_slot(vm, |vm| {
        if !vm.enter_stack_guard(1) {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        vm.clear_pending_thrown();
        let callers = vm.frames.len();
        let mut guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered: true,
            root_base: None,
        };
        let outcome = collect_js_loop(guard.run.vm, host, &direct, out);
        guard.run.armed = false;
        drop(guard);
        outcome.map(|()| true)
    })
}

fn collect_js_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    direct: &Direct,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    loop {
        vm.safe_point(host);
        if vm.parked_gen.is_some() {
            super::super::iter::spill_parked(vm);
        }
        let first = vm.handle_stack.len();
        direct.push(vm, [], FRAME_COLLECTS)?;
        let step = match run(vm, host) {
            Ok(step) => step,
            Err(err) => {
                vm.handle_stack.truncate(first);
                return Err(err);
            }
        };
        drain_handles(vm, first, out)?;
        if step.is_empty() {
            return Ok(());
        }
        let Some(id) = step.as_object() else {
            return Err(super::super::known_error::not_an_object(
                vm,
                step,
                crate::compiler::bytecode::CHECK_STEP_RESULT,
            ));
        };
        let Some(value) = read_step(vm, host, step, id)? else {
            return Ok(());
        };
        push_collected(vm, out, value)?;
    }
}

fn drain_handles(vm: &mut Vm, first: usize, out: &mut Vec<Value>) -> Result<(), JsError> {
    let added = vm.handle_stack.len().saturating_sub(first);
    if let Err(error) = append_handles(vm, first, added, out) {
        vm.handle_stack.truncate(first);
        return Err(error);
    }
    vm.handle_stack.truncate(first);
    if vm.handle_stack.capacity() > 1024 {
        vm.handle_stack.shrink_to(1024);
    }
    Ok(())
}

fn append_handles(
    vm: &mut Vm,
    first: usize,
    added: usize,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    let Some(total) = out.len().checked_add(added) else {
        return Err(range_error());
    };
    if total > u32::MAX as usize {
        return Err(range_error());
    }
    out.try_reserve(added).map_err(|_| range_error())?;
    for index in first..vm.handle_stack.len() {
        let value = vm.handle_stack[index];
        if value.is_gc_managed() {
            vm.root_temp(value);
        }
        out.push(value);
    }
    Ok(())
}

fn read_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    step: Value,
    id: ObjectId,
) -> Result<Option<Value>, JsError> {
    if Some(vm.heap.header(id).shape) == vm.intrinsics.iter_result_shape {
        let value = vm.heap.inline_value(id, 0);
        let done = vm.heap.inline_value(id, 1);
        return Ok((!super::super::ops::to_boolean(vm, done)).then_some(value));
    }
    let base = vm.enter_roots();
    vm.root_temp(step);
    let outcome = read_step_properties(vm, host, step);
    vm.exit_roots(base);
    outcome
}

fn read_step_properties(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    step: Value,
) -> Result<Option<Value>, JsError> {
    let done = super::super::iter::step_property(vm, host, step, crate::atom::Atom::DONE)?;
    if super::super::ops::to_boolean(vm, done) {
        return Ok(None);
    }
    super::super::iter::step_property(vm, host, step, crate::atom::Atom::VALUE).map(Some)
}

fn push_collected(vm: &mut Vm, out: &mut Vec<Value>, value: Value) -> Result<(), JsError> {
    vm.charge_work(NATIVE_WORK_PER_STEP)?;
    let Some(total) = out.len().checked_add(1) else {
        return Err(range_error());
    };
    if total > u32::MAX as usize {
        return Err(range_error());
    }
    out.try_reserve(1).map_err(|_| range_error())?;
    if value.is_gc_managed() {
        vm.root_temp(value);
    }
    out.push(value);
    Ok(())
}
