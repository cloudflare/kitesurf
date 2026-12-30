// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that a built-in calls once per element. A typical one is so short that checking
//! it before every call costs more than running it, so the built-in checks it once.

use alloc::boxed::Box;
use alloc::vec::Vec;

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
use super::super::{ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, RunStep, TIER_UP_BACK_EDGES, Vm};
use super::start::{
    Place, Target, closure_parts, find_plain, pass, push, target_cached, target_from_cached,
};
use super::{ERR_MAX_STACK, ERR_NO_CHUNK, body_of, closure_chunk, forward, push_invoke_frame};

#[path = "driver.rs"]
mod driver;
#[path = "replace.rs"]
mod replace;
pub(crate) use replace::{ActiveReplace, replace_in_loop};

/// A function together with the receiver of all its calls. Built-ins get one from
/// `with_callback_dyn`, whose guard covers every call that is made with it.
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
    bound_this: bool,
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
        let mut bound_this = false;
        if let Some(function) = forward::bound_function(vm, closure) {
            closure = function.target.as_object()?;
            this = function.this;
            bound = function.args;
            bound_this = true;
        }
        let target = find_plain(vm, closure)?;
        Some(Self {
            closure,
            chunk: target.chunk,
            this: constant_receiver(vm, target.entry, this)?,
            params: target.entry.parameters() as u16,
            bound_this,
            bound,
        })
    }

    /// Pushes a frame, and looks the function up again for each. That also finds out about code
    /// that is gone before there is a frame to clean up.
    #[inline(always)]
    pub(super) fn push(&self, vm: &mut Vm, args: &[Value], purpose: u16) -> Result<(), JsError> {
        let base = self.push_frame_for(vm, args.len(), purpose)?;
        pass(vm, base, self.this, args);
        Ok(())
    }

    #[inline(always)]
    fn push_frame_for(&self, vm: &mut Vm, argc: usize, purpose: u16) -> Result<usize, JsError> {
        if vm.frames.len() >= MAX_CALL_DEPTH {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        let Some(target) = find_plain(vm, self.closure) else {
            return Err(missing_code(vm, Value::from_object(self.closure)));
        };
        let base = vm.register_top();
        let place = Place {
            flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | purpose,
            ..Place::new(base, argc)
        };
        push(vm, &target, place);
        Ok(base)
    }

    #[inline(always)]
    fn push_two_receiver(
        &self,
        vm: &mut Vm,
        this: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<(), JsError> {
        if vm.parked_gen.is_some() {
            super::super::iter::spill_parked(vm);
        }
        let base = self.push_frame_for(vm, 2, 0)?;
        if let Some(slots) = vm.regs.get_mut(base..base + 3) {
            slots[0] = this;
            slots[1] = arg0;
            slots[2] = arg1;
        }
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
    /// Calls with an explicit object receiver and two register arguments so hot walks like
    /// JSON revivers keep the outer callback guards without spilling slices to the stack.
    #[inline(never)]
    pub(crate) fn call_two_with_this(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, JsError> {
        vm.check_runnable()?;
        vm.charge_one_step()?;
        let Some(direct) = &self.direct else {
            return self.call_two_slow(vm, host, this, arg0, arg1);
        };
        let Some(receiver) = resolve_receiver(direct, this).filter(|_| direct.bound.is_empty())
        else {
            return self.call_two_slow(vm, host, this, arg0, arg1);
        };
        vm.clear_pending_thrown();
        direct.push_two_receiver(vm, receiver, arg0, arg1)?;
        run(vm, host)
    }

    #[cold]
    #[inline(never)]
    fn call_two_slow(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, JsError> {
        self.call_with_this_slow(vm, host, this, &[arg0, arg1])
    }

    /// Calls with an explicit object receiver and arbitrary arguments under the active
    /// callback guards, falling back to `call_value` for exotic or primitive-receiver calls.
    #[cold]
    #[inline(never)]
    pub(crate) fn call_with_this(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        vm.check_runnable()?;
        vm.charge_one_step()?;
        self.call_with_this_slow(vm, host, this, args)
    }

    #[cold]
    #[inline(never)]
    fn call_with_this_slow(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let Some(direct) = &self.direct else {
            return vm.call_value(self.callee, this, args, host);
        };
        let Some(receiver) = resolve_receiver(direct, this) else {
            return vm.call_value(self.callee, this, args, host);
        };
        vm.clear_pending_thrown();
        if !direct.bound.is_empty() {
            direct.push_list(vm, args)?;
        } else {
            if vm.parked_gen.is_some() {
                super::super::iter::spill_parked(vm);
            }
            let base = direct.push_frame_for(vm, args.len(), 0)?;
            pass(vm, base, receiver, args);
        }
        run(vm, host)
    }

    /// Calls the function, for the same part of the budget as in `rounds`. Only what the caller
    /// still uses afterwards needs a root, because the function may drop the last reference.
    #[inline]
    pub(crate) fn call(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        self.invoke(vm, host, args)
    }

    #[inline]
    fn invoke(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.invoke_direct(vm, host, args, false)
    }

    /// Calls the direct closure frame, or copies the arguments when they are bound or long.
    #[inline(always)]
    fn invoke_direct(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
        list: bool,
    ) -> Result<Value, JsError> {
        let Some(direct) = &self.direct else {
            return vm.call_value(self.callee, self.this, args, host);
        };
        vm.clear_pending_thrown();
        if list || !direct.bound.is_empty() {
            direct.push_list(vm, args)?;
        } else {
            direct.push(vm, args, 0)?;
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
            [text, at, input] => self.call(vm, host, &[text, at, input]),
            [text, one, at, input] => self.call(vm, host, &[text, one, at, input]),
            [text, one, two, at, input] => self.call(vm, host, &[text, one, two, at, input]),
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
        self.invoke_direct(vm, host, args, true)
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
        let value = match self.invoke(vm, host, &[left, right]) {
            Ok(value) => value,
            Err(err) => {
                *error = Some(err);
                return OrderStep::Error;
            }
        };
        if let Some(less) = negative_fast(value) {
            return if less {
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

#[inline(always)]
fn resolve_receiver(direct: &Direct, this: Value) -> Option<Value> {
    if direct.bound_this {
        Some(direct.this)
    } else {
        this.is_object().then_some(this)
    }
}

/// Whether `value` is a negative number, without coercing anything else.
#[inline(always)]
fn negative_fast(value: Value) -> Option<bool> {
    if let Some(int) = value.as_i32() {
        return Some(int < 0);
    }
    value.is_f64().then(|| value.as_f64_unchecked() < 0.0)
}

#[cold]
#[inline(never)]
fn charge_order_work(vm: &mut Vm) -> Result<(), JsError> {
    vm.charge_work(super::super::ELEMENT_ACCESS_WORK)
}

#[inline(always)]
fn run(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let roots = vm.heap.roots.len();
    let result = run_invoked_frame(vm, host);
    vm.heap.roots.truncate(roots);
    result
}

/// Runs the top invoke frame to completion under the caller's active-frame guard.
/// Avoids saving and restoring active-frame cells on every callback iteration.
#[inline(always)]
fn run_invoked_frame(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    vm.safe_point(host);
    if vm.is_terminated() {
        super::pop_frame_for_unwind(vm);
        return Err(vm.take_failure(host));
    }
    loop {
        let RunStep::Return(value) = vm.run_bytecode_unguarded(host) else {
            continue;
        };
        if vm.has_failure() {
            return Err(vm.take_failure(host));
        }
        vm.clear_pending_thrown();
        return Ok(value);
    }
}

type CallbackBody<'a> =
    dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, &Callback) -> Result<(), JsError> + 'a;

/// Runs a loop that calls `callee` with the receiver `this`. When the stack is already full,
/// it is the first call that throws, so a loop without elements still succeeds.
#[inline(never)]
pub(crate) fn with_callback_dyn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    body: &mut CallbackBody<'_>,
) -> Result<(), JsError> {
    super::super::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let base = vm.enter_roots();
        vm.root_temp(callee);
        vm.root_temp(this);
        let direct = Direct::new(vm, callee, this).filter(|_| vm.enter_stack_guard(1));
        let entered = direct.is_some();
        let callback = Callback {
            callee,
            this,
            direct,
        };
        driver::guarded_loop(vm, host, entered, Some(base), |vm, host, _| {
            super::super::slot::with_active_frame_guard(|| body(vm, host, &callback))
        })
    })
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
        driver::guarded_loop(vm, host, guarded, Some(base), |vm, host, _| {
            super::super::slot::with_active_frame_guard(|| body(vm, host, guarded))
        })
    })
}

#[cold]
#[inline(never)]
fn reaction_target_cold(vm: &mut Vm, handler: ObjectId) -> Option<Target> {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(handler));
    let target = find_plain(vm, handler);
    vm.exit_roots(base);
    target
}

/// Caches the chunk entry a microtask wave reuses so each reaction skips `CallCache` probing.
/// The eviction count invalidates it whenever chunks swap or sweep between jobs.
#[derive(Clone, Copy)]
pub(crate) struct ReactionChunkCache {
    chunk: u32,
    evictions: u32,
    entry: Entry,
    body: usize,
    code: usize,
}

impl ReactionChunkCache {
    pub(crate) const EMPTY: Self = Self {
        chunk: 0,
        evictions: 0,
        entry: Entry::from_raw(0),
        body: 0,
        code: 0,
    };
}

/// Pushes a plain reaction handler frame when the stack and cache allow it, returning the
/// caller's frame depth so a failed run can pop the frames the handler pushed.
#[inline(always)]
fn push_reaction_handler_argc<const ARGC: usize>(
    vm: &mut Vm,
    handler: ObjectId,
    arg0: Value,
    cache: Option<&mut ReactionChunkCache>,
) -> Option<usize> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, handler)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = match cache {
        Some(cached)
            if cached.chunk == chunk.0.get() && cached.evictions == vm.chunks.evictions() =>
        {
            target_from_cached(
                &vm.heap,
                handler,
                index,
                chunk,
                marks,
                cached.entry,
                cached.body,
                cached.code,
            )?
        }
        cache => {
            let target = target_cached(vm, handler, index, chunk, marks)
                .or_else(|| reaction_target_cold(vm, handler))?;
            if let Some(cache) = cache {
                cache.chunk = chunk.0.get();
                cache.evictions = vm.chunks.evictions();
                cache.entry = target.entry;
                cache.body = target.body;
                cache.code = target.code;
            }
            target
        }
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return None;
    }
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
        ..Place::new(base, ARGC)
    };
    let callers = vm.frames.len();
    push(vm, &target, place);
    vm.regs[base] = this;
    if ARGC == 1 {
        vm.regs[base + 1] = arg0;
    }
    Some(callers)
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
    if guarded && let Some(callers) = push_reaction_handler_argc::<1>(vm, handler, arg0, None) {
        return run_reaction_frame(vm, host, callers);
    }
    call_reaction_slow(vm, host, handler, arg0)
}

/// Calls a plain reaction handler in a microtask wave, reusing its cached chunk entry.
/// Falls back to the general call path for anything the cache cannot run.
#[inline(always)]
pub(crate) fn call_reaction_handler_cached_slot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
    arg0: Value,
    cache: &mut ReactionChunkCache,
) -> Result<Value, Value> {
    if let Some(callers) = push_reaction_handler_argc::<1>(vm, handler, arg0, Some(cache)) {
        return run_reaction_frame_slot(vm, host, callers);
    }
    call_reaction_slow(vm, host, handler, arg0)
}

/// Calls a plain zero-argument reaction handler in a microtask wave with the chunk cache.
/// Falls back to the general call path for anything the cache cannot run.
#[inline(always)]
pub(crate) fn call_reaction_handler_zero_slot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
    cache: &mut ReactionChunkCache,
) -> Result<Value, Value> {
    if let Some(callers) =
        push_reaction_handler_argc::<0>(vm, handler, Value::UNDEFINED, Some(cache))
    {
        return run_reaction_frame_slot(vm, host, callers);
    }
    call_reaction_zero_slow(vm, host, handler)
}

/// Calls a plain zero-argument reaction handler in the loop when the stack guard allows it.
/// Falls back to the general call path for anything the stack guard rejects.
#[inline]
pub(crate) fn call_reaction_handler_zero(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
    guarded: bool,
) -> Result<Value, Value> {
    if guarded
        && let Some(callers) = push_reaction_handler_argc::<0>(vm, handler, Value::UNDEFINED, None)
    {
        return run_reaction_frame(vm, host, callers);
    }
    call_reaction_zero_slow(vm, host, handler)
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
        return settle_reaction(vm, callers, value);
    }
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
        return settle_reaction(vm, callers, value);
    }
}

#[inline(always)]
fn settle_reaction(vm: &mut Vm, callers: usize, value: Value) -> Result<Value, Value> {
    if vm.has_failure() {
        return Err(take_reaction_error(vm, callers));
    }
    if vm.pending_thrown_error.is_some() {
        vm.clear_pending_thrown();
    }
    Ok(value)
}

#[cold]
#[inline(never)]
fn take_reaction_error(vm: &mut Vm, callers: usize) -> Value {
    driver::pop_frames(vm, callers);
    if vm.is_terminated() {
        vm.pending_throw = None;
        vm.clear_pending_thrown();
        return Value::UNDEFINED;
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
    if !vm.is_terminated()
        && let Some(outcome) = crate::builtins::promise::try_outcome(vm, handler)
    {
        return outcome;
    }
    vm.call_value(Value::from_object(handler), Value::UNDEFINED, &[arg0], host)
        .map_err(|error| crate::vm::caught_value(vm, &error))
}

#[cold]
#[inline(never)]
fn call_reaction_zero_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: ObjectId,
) -> Result<Value, Value> {
    vm.call_value(Value::from_object(handler), Value::UNDEFINED, &[], host)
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
    let Some(sort) = vm
        .active_sort
        .as_deref_mut()
        .filter(|sort| ((sort.frame_depth ^ frames_len) | (sort.reg_base ^ base)) == 0)
    else {
        return vm.active_replace.is_some() && replace::step_replace_fast(vm, reg_base, value);
    };
    let Some(less) = negative_fast(value) else {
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
    let extra = usize::from(sort.extra_params);
    if base + 3 + extra > vm.regs.len() {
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
    {
        let end = vm.frames.last().map_or(0, |frame| frame.reg_end() as usize);
        super::rounds::poison_unwritten(&mut vm.regs, base + 3 + extra, end);
    }
    true
}

struct ActiveSortGuard<'a> {
    vm: &'a mut Vm,
    saved: Option<Box<ActiveSort>>,
    callers: usize,
}

impl Drop for ActiveSortGuard<'_> {
    fn drop(&mut self) {
        driver::pop_frames(self.vm, self.callers);
        if let Some(saved) = self.saved.take() {
            self.vm.active_sort = Some(saved);
        } else if let Some(slot) = self.vm.active_sort.as_deref_mut() {
            slot.frame_depth = 0;
            slot.machine.release_buffers();
        }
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
    if let Some(less) = negative_fast(value) {
        return Ok(less);
    }
    driver::pop_frames(vm, callers);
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
    direct.push(guard.vm, &[first_left, first_right], FRAME_IS_ROUND)?;
    driver::sync_frame(guard.vm, driver::ActiveKind::Sort);

    let roots = guard.vm.heap.roots.len();
    let mut on_return =
        |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value| -> Result<bool, JsError> {
            if vm
                .active_sort
                .as_deref()
                .is_none_or(|sort| sort.machine.is_done())
            {
                return Ok(true);
            }
            let less = classify_sort_slow(vm, host, value, callers)?;
            driver::step_round(vm, host, false)?;
            let mut pair = [Value::UNDEFINED; 2];
            let has_next = vm
                .active_sort
                .as_deref_mut()
                .is_some_and(|sort| sort.machine.step_into(less, &mut pair));
            if !has_next {
                return Ok(true);
            }
            let [next_left, next_right] = pair;
            if vm.fuel != u64::MAX {
                charge_order_work(vm)?;
            }
            let base = driver::next_round(
                vm,
                direct,
                callers,
                &[next_left, next_right],
                driver::ActiveKind::Sort,
                false,
            )?;
            if let Some([a, b]) = vm.regs.get_mut(base + 1..base + 3) {
                *a = next_left;
                *b = next_right;
            }
            Ok(false)
        };
    driver::run_loop(guard.vm, host, roots, &mut on_return)?;
    if let Some(sort) = guard.vm.active_sort.as_deref_mut() {
        *values = sort.machine.take_values();
    }
    Ok(())
}

/// Runs a plain JS sort comparator inside `run_u32` via `ActiveSort`, returning `Ok(false)`
/// when the comparator needs the general `with_callback_dyn` path instead.
pub(crate) fn sort_in_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut Vec<Value>,
    comparator: Value,
) -> Result<bool, JsError> {
    let mut run = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, direct: &Direct, callers: usize| {
        run_sort_driver(vm, host, direct, values, callers).map(|()| Value::UNDEFINED)
    };
    driver::with_direct_loop(vm, host, comparator, &[], &mut run).map(|result| result.is_some())
}

/// Returns `Some(descending)` when `comparator` is a plain JS function returning `a - b` or
/// `b - a`. Re-checks via `find_plain` each call so evicted or replaced chunks stay safe.
pub(crate) fn trivial_sub_comparator(vm: &mut Vm, comparator: Value) -> Option<bool> {
    let id = comparator.as_object()?;
    find_plain(vm, id)?.entry.trivial_sub_descending()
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
        driver::guarded_loop(vm, host, true, None, |vm, host, _| {
            super::super::slot::with_active_frame_guard(|| collect_js_loop(vm, host, &direct, out))
        })
        .map(|()| true)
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
        direct.push(vm, &[], FRAME_COLLECTS)?;
        let step = match run(vm, host) {
            Ok(step) => step,
            Err(err) => {
                vm.handle_stack.truncate(first);
                return Err(err);
            }
        };
        if vm.handle_stack.len() != first {
            drain_handles(vm, first, out)?;
        }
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

/// Reserves room for `added` more collected values, bounded by the array length limit.
fn reserve_out(out: &mut Vec<Value>, added: usize) -> Result<(), JsError> {
    let Some(total) = out.len().checked_add(added) else {
        return Err(range_error());
    };
    if total > u32::MAX as usize {
        return Err(range_error());
    }
    out.try_reserve(added).map_err(|_| range_error())
}

fn append_handles(
    vm: &mut Vm,
    first: usize,
    added: usize,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    reserve_out(out, added)?;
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

#[inline(always)]
fn push_collected(vm: &mut Vm, out: &mut Vec<Value>, value: Value) -> Result<(), JsError> {
    vm.charge_work(NATIVE_WORK_PER_STEP)?;
    if out.len() == out.capacity() || out.len() >= u32::MAX as usize {
        reserve_out(out, 1)?;
    }
    if value.is_gc_managed() {
        vm.root_temp(value);
    }
    out.push(value);
    Ok(())
}
