// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The single way Rust calls back into JS: guarded plain-closure invocation and repeated
//! callback sessions with shared rooting, stack and unwind protection.

use smallvec::SmallVec;

use crate::builtins::function::FLAG_BOUND;
use crate::builtins::sort::OrderStep;
use crate::builtins::to_num;
use crate::compiler::bytecode::Entry;
use crate::error::{ErrorKind, JsError};
use crate::heap::FLAG_CTOR;
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::frame::{FRAME_COLLECTS, FRAME_IS_GUARDED, FRAME_IS_INVOKE, MAX_CALL_DEPTH};
use super::super::{
    ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, NativeCallGuard, RunStep, Vm, VmRunGuard,
};
use super::start::{Place, Target, closure_parts, find_plain, pass, push, target_cached};
use super::{
    ERR_MAX_STACK, ERR_NO_CHUNK, body_of, closure_chunk, forward, pop_frame_for_unwind,
    push_invoke_frame,
};

/// Protects all calls of a loop the way `call_value` protects a single one: a panic leaves no
/// frame behind, and the calls count as one more level of native recursion.
struct LoopGuard<'a> {
    run: VmRunGuard<'a>,
    entered: bool,
    root_base: Option<usize>,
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

/// Pops the frames left by a driver's calls, down to those that were there before it.
#[cold]
#[inline(never)]
fn pop_frames(vm: &mut Vm, callers: usize) {
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
}

/// Runs `body` under the loop guard: the unwind guard covers every frame the body pushes, and
/// the root frame and stack-guard entry are released on every exit path.
#[inline(always)]
fn guarded_loop<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entered: bool,
    root_base: Option<usize>,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, usize) -> Result<T, JsError>,
) -> Result<T, JsError> {
    let callers = vm.frames.len();
    let mut guard = LoopGuard {
        run: VmRunGuard::new(vm, callers),
        entered,
        root_base,
    };
    let result = body(guard.run.vm, host, callers);
    guard.run.armed = false;
    drop(guard);
    result
}

/// Runs a single plain closure frame from Rust under the shared stack, root and unwind guards.
/// Callers resolve `target` with `find_plain` first so only plain closures use this path.
pub(crate) fn invoke_plain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: &Target,
    this: Value,
    args: &[Value],
    weight: u32,
) -> Result<Value, JsError> {
    let Some(guard) = NativeCallGuard::enter_weighted(vm, weight) else {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    };
    let vm = &mut *guard.vm;
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    let callers = vm.frames.len();
    let mut run_guard = VmRunGuard::new(vm, callers);
    let base = run_guard.vm.enter_roots();
    run_guard.vm.root_temp(Value::from_object(target.closure));
    run_guard.vm.root_temp(this);
    for &arg in args {
        run_guard.vm.root_temp(arg);
    }
    if run_guard.vm.parked_gen.is_some() {
        super::super::iter::spill_parked(run_guard.vm);
    }
    run_guard.vm.clear_pending_thrown();
    let frame_base = run_guard.vm.register_top();
    let place = Place {
        flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED,
        ..Place::new(frame_base, args.len())
    };
    push(run_guard.vm, target, place);
    pass(run_guard.vm, frame_base, this, args);
    let outcome = run_guard.vm.run_top_frame(host);
    run_guard.armed = false;
    run_guard.vm.exit_roots(base);
    outcome
}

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
    pub(super) fn push(&self, vm: &mut Vm, args: &[Value], purpose: u16) -> Result<(), JsError> {
        if vm.frames.len() >= MAX_CALL_DEPTH {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        let Some(target) = find_plain(vm, self.closure) else {
            return Err(missing_code(vm, Value::from_object(self.closure)));
        };
        let base = vm.register_top();
        let place = Place {
            flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | purpose,
            ..Place::new(base, args.len())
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
    pub(crate) fn call(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        let roots = vm.heap.roots.len();
        for &arg in args {
            if arg.is_gc_managed() {
                vm.root_temp(arg);
            }
        }
        let result = self.invoke(vm, host, args);
        vm.heap.roots.truncate(roots);
        result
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
#[inline(always)]
fn run_invoked_frame(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    vm.safe_point(host);
    loop {
        let RunStep::Return(value) = vm.run_bytecode_unguarded(host) else {
            continue;
        };
        if vm.pending_error.is_some() || vm.pending_throw.is_some() {
            return Err(vm.take_failure(host));
        }
        vm.clear_pending_thrown();
        return Ok(value);
    }
}

/// Runs a loop that calls `callee` with the receiver `this`. When the stack is already full,
/// it is the first call that throws, so a loop without elements still succeeds.
#[inline(never)]
pub(crate) fn with_callback_dyn(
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
        let callback = Callback {
            callee,
            this,
            direct,
        };
        guarded_loop(vm, host, entered, Some(base), |vm, host, _| {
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
        guarded_loop(vm, host, guarded, Some(base), |vm, host, _| {
            super::super::slot::with_active_frame_guard(|| body(vm, host, guarded))
        })
    })
}

/// Pushes a plain reaction handler frame when the stack and cache allow it, returning the
/// caller's frame depth so a failed run can pop the frames the handler pushed.
#[inline(always)]
fn push_reaction_handler(vm: &mut Vm, handler: ObjectId, arg0: Value) -> Option<usize> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, handler)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, handler, index, chunk, marks)?;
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
        ..Place::new(base, 1)
    };
    let callers = vm.frames.len();
    push(vm, &target, place);
    pass(vm, base, this, &[arg0]);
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
    if guarded && let Some(callers) = push_reaction_handler(vm, handler, arg0) {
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
        return settle_reaction(vm, callers, value);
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
    if let Some(callers) = push_reaction_handler(vm, handler, arg0) {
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
        return settle_reaction(vm, callers, value);
    }
}

#[inline(always)]
fn settle_reaction(vm: &mut Vm, callers: usize, value: Value) -> Result<Value, Value> {
    if vm.pending_error.is_some() || vm.pending_throw.is_some() {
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
    pop_frames(vm, callers);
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
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(direct.closure));
        vm.root_temp(direct.this);
        guarded_loop(vm, host, true, Some(base), |vm, host, _| {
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

fn push_collected(vm: &mut Vm, out: &mut Vec<Value>, value: Value) -> Result<(), JsError> {
    vm.charge_work(NATIVE_WORK_PER_STEP)?;
    reserve_out(out, 1)?;
    if value.is_gc_managed() {
        vm.root_temp(value);
    }
    out.push(value);
    Ok(())
}
