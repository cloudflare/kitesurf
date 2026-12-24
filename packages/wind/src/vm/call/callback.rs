// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that a built-in calls once per element. A typical one is so short that checking
//! it before every call costs more than running it, so the built-in checks it once.

use core::cell::Cell;

use smallvec::SmallVec;

use crate::builtins::function::FLAG_BOUND;
use crate::builtins::sort::OrderStep;
use crate::builtins::to_num;
use crate::compiler::bytecode::Entry;
use crate::error::{ErrorKind, JsError};
use crate::heap::FLAG_CTOR;
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::frame::{
    FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GENERATOR,
    FRAME_IS_GUARDED, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH,
};
use super::super::{NATIVE_WORK_PER_STEP, RunStep, Vm, VmRunGuard};
use super::start::{Place, Target, closure_parts, find_plain, pass, push, rewind_known, target_cached};
use super::{
    ERR_MAX_STACK, ERR_NO_CHUNK, body_of, closure_chunk, forward, pop_frame_for_unwind,
    push_invoke_frame,
};

/// A function together with the receiver of all its calls. Built-ins get one from
/// `with_callback`, whose guard covers every call that is made with it.
pub(crate) struct Callback {
    callee: Value,
    this: Value,
    direct: Option<Direct>,
    callers: usize, // the number of frames below the ones that this pushes
}

/// A function whose calls need a frame and nothing else. Generators, async functions, classes,
/// proxies and native functions do more, and leave each call to `call_value`.
struct Direct {
    target: Cell<Target>,
    epoch: Cell<u32>,
    lazy: Cell<bool>,
    this: Value,
    params: u16,
    bound: SmallVec<[Value; 8]>,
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

/// Whether `chunk` still holds the stub of a function that has not compiled yet.
fn is_lazy(vm: &Vm, chunk: ChunkId) -> bool {
    vm.chunks
        .get(chunk)
        .and_then(|chunk| chunk.as_resident())
        .is_some_and(|body| body.lazy_id().is_some())
}

impl Direct {
    fn new(vm: &mut Vm, callee: Value, this: Value) -> Option<Self> {
        let mut closure = callee.as_object()?;
        let mut this = this;
        let mut bound = SmallVec::new();
        if let Some(function) = forward::bound_function(vm, closure) {
            closure = function.target.as_object()?;
            this = function.this;
            bound = function.args;
        }
        let target = find_plain(vm, closure)?;
        let lazy = is_lazy(vm, target.chunk);
        Some(Self {
            target: Cell::new(target),
            epoch: Cell::new(vm.chunks.evictions()),
            lazy: Cell::new(lazy),
            this: constant_receiver(vm, target.entry, this)?,
            params: target.entry.parameters() as u16,
            bound,
        })
    }

    /// Pushes a frame. The function was looked up once, and only code that went away or a lazy
    /// stub that compiled itself needs another look, before there is a frame to clean up.
    #[inline(always)]
    fn push<const N: usize>(
        &self,
        vm: &mut Vm,
        args: [Value; N],
        purpose: u16,
    ) -> Result<(), JsError> {
        if vm.frames.len() >= MAX_CALL_DEPTH {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        let target = if !self.lazy.get() && vm.chunks.evictions() == self.epoch.get() {
            self.target.get()
        } else {
            self.refresh(vm)?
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

    /// Looks the function up again after eviction or a lazy stub compiled in place.
    #[cold]
    #[inline(never)]
    fn refresh(&self, vm: &mut Vm) -> Result<Target, JsError> {
        let closure = self.target.get().closure;
        let Some(target) = find_plain(vm, closure) else {
            return Err(missing_code(vm, Value::from_object(closure)));
        };
        self.lazy.set(is_lazy(vm, target.chunk));
        self.target.set(target);
        self.epoch.set(vm.chunks.evictions());
        Ok(target)
    }

    /// Pushes a frame for bound arguments or a list of any length. Few functions get either, and
    /// all others would have to make room for the copy.
    #[inline(never)]
    fn push_list(&self, vm: &mut Vm, args: &[Value]) -> Result<(), JsError> {
        let target = self.target.get();
        let mut all = self.bound.clone();
        all.extend_from_slice(args);
        push_invoke_frame(vm, target.closure, target.chunk, self.this, &all)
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
        if vm.pending_thrown_error.is_some() {
            vm.clear_pending_thrown();
        }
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

    /// Compares two values for a sort without returning a multi-word `Result` through memory.
    /// Keeps the comparator frame alive across calls and checks safe points every 8 rounds.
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
        let Some(direct) = &self.direct else {
            return self.order_cold(vm, host, left, right, error);
        };
        if !direct.bound.is_empty() || vm.frames.len() <= self.callers {
            return self.order_cold(vm, host, left, right, error);
        }
        let base = vm.top_reg_base();
        rewind_known(vm, 2, usize::from(direct.params));
        pass(vm, base, direct.this, [left, right]);
        let rounds = vm.tier_up.rounds.wrapping_add(1);
        vm.tier_up.rounds = rounds;
        if rounds & 7 == 0 {
            vm.safe_point(host);
        }
        let roots = vm.heap.roots.len();
        let step = vm.run_u32(host);
        vm.heap.roots.truncate(roots);
        let RunStep::Return(value) = step else {
            return self.finish_order_slow(vm, host, roots, error);
        };
        if vm.pending_error.is_some() || vm.pending_throw.is_some() {
            return take_order_error(vm, host, error);
        }
        if vm.pending_thrown_error.is_some() {
            vm.clear_pending_thrown();
        }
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
        self.order_non_number(vm, host, value, error)
    }

    #[cold]
    #[inline(never)]
    fn order_cold(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        left: Value,
        right: Value,
        error: &mut Option<JsError>,
    ) -> OrderStep {
        let args = [left, right];
        let result = match &self.direct {
            Some(direct) if direct.bound.is_empty() => {
                if let Err(err) = direct.push(vm, args, FRAME_IS_ROUND) {
                    *error = Some(err);
                    return OrderStep::Error;
                }
                run(vm, host)
            }
            _ => self.invoke(vm, host, args),
        };
        match result {
            Ok(value) => self.classify_order(vm, host, value, error),
            Err(err) => {
                *error = Some(err);
                OrderStep::Error
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn finish_order_slow(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        roots: usize,
        error: &mut Option<JsError>,
    ) -> OrderStep {
        loop {
            let step = vm.run_u32(host);
            vm.heap.roots.truncate(roots);
            let RunStep::Return(value) = step else {
                continue;
            };
            if vm.pending_error.is_some() || vm.pending_throw.is_some() {
                return take_order_error(vm, host, error);
            }
            if vm.pending_thrown_error.is_some() {
                vm.clear_pending_thrown();
            }
            return self.classify_order(vm, host, value, error);
        }
    }

    #[cold]
    #[inline(never)]
    fn classify_order(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        error: &mut Option<JsError>,
    ) -> OrderStep {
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
        self.order_non_number(vm, host, value, error)
    }

    #[cold]
    #[inline(never)]
    fn order_non_number(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        error: &mut Option<JsError>,
    ) -> OrderStep {
        self.release(vm);
        match to_num(vm, host, value) {
            Ok(number) => {
                if number < 0.0 {
                    OrderStep::Less
                } else {
                    OrderStep::NotLess
                }
            }
            Err(err) => {
                *error = Some(err);
                OrderStep::Error
            }
        }
    }

    /// Removes the frame that `order_step` has kept. A frame whose code could not be run is still
    /// there as well, and nothing else would remove it.
    fn release(&self, vm: &mut Vm) {
        while vm.frames.len() > self.callers {
            pop_frame_for_unwind(vm);
        }
    }
}

#[cold]
#[inline(never)]
fn charge_order_work(vm: &mut Vm) -> Result<(), JsError> {
    vm.charge_work(super::super::ELEMENT_ACCESS_WORK)
}

#[cold]
#[inline(never)]
fn take_order_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error: &mut Option<JsError>,
) -> OrderStep {
    *error = Some(vm.take_failure(host));
    OrderStep::Error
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
struct LoopGuard<'a> {
    run: VmRunGuard<'a>,
    entered: bool,
}

impl Drop for LoopGuard<'_> {
    fn drop(&mut self) {
        if self.entered {
            self.run.vm.leave_stack_guard(1);
        }
    }
}

/// Runs a loop that calls `callee` with the receiver `this`. When the stack is already full,
/// it is the first call that throws, so a loop without elements still succeeds.
pub(crate) fn with_callback<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, &Callback) -> Result<T, JsError>,
) -> Result<T, JsError> {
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
        callers,
    };
    let mut guard = LoopGuard {
        run: VmRunGuard::new(vm, callers),
        entered,
    };
    let result = body(guard.run.vm, host, &callback);
    callback.release(guard.run.vm);
    guard.run.armed = false;
    drop(guard);
    vm.exit_roots(base);
    result
}

/// Holds one root frame, panic guard and stack-guard entry across a microtask drain.
/// Plain reaction handlers then push frames directly without re-entering `call_value`.
pub(crate) fn with_microtask_drain<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, bool) -> Result<T, JsError>,
) -> Result<T, JsError> {
    vm.clear_pending_thrown();
    let base = vm.enter_roots();
    let guarded = vm.enter_stack_guard(1);
    let callers = vm.frames.len();
    let mut guard = LoopGuard {
        run: VmRunGuard::new(vm, callers),
        entered: guarded,
    };
    let result = body(guard.run.vm, host, guarded);
    guard.run.armed = false;
    drop(guard);
    vm.exit_roots(base);
    result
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
        && let Some(target) = target_cached(vm, handler, index, chunk)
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
        let step = vm.run_u32(host);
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

/// Drops the frame of a function that Rust has called, unless its return needs more work. Such
/// a frame starts after the registers of its caller, so nothing there has to be restored.
#[inline]
pub(crate) fn finish_invoked(vm: &mut Vm) -> bool {
    const OTHER: u16 = FRAME_IS_ENTRY
        | FRAME_IS_GENERATOR
        | FRAME_IS_CONSTRUCT
        | FRAME_HAS_COLD
        | FRAME_HAS_PARKED;
    let Some(frame) = vm.frames.last() else {
        return false;
    };
    let (flags, reg_base) = (frame.flags, frame.reg_base);
    if flags & (OTHER | FRAME_IS_INVOKE) != FRAME_IS_INVOKE || vm.open_upvals_top > reg_base {
        return false;
    }
    // A sort goes on with the same frame, see `Callback::order_step`. Its next comparison only
    // has to replace the arguments.
    if flags & FRAME_IS_ROUND == 0 {
        vm.frames.pop();
    }
    true
}
