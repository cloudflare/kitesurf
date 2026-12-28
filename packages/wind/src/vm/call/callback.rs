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
use crate::vm::gale::rt::{GaleCallback, GaleSession};

use super::super::frame::{
    FRAME_COLLECTS, FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY,
    FRAME_IS_GENERATOR, FRAME_IS_GUARDED, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH,
};
use super::super::{ELEMENT_ACCESS_WORK, NATIVE_WORK_PER_STEP, RunStep, Vm};
use super::start::{Place, closure_parts, find_direct, pass, push, target_cached};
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
    pub(super) bound: SmallVec<[Value; 8]>,
    gale: Option<GaleCallback>,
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
        let target = find_direct(vm, closure)?;
        let this = constant_receiver(vm, target.entry, this)?;
        let gale = if bound.is_empty() {
            vm.gale_prepare_callback(closure, this)
        } else {
            None
        };
        Some(Self {
            closure,
            chunk: target.chunk,
            this,
            params: target.entry.parameters() as u16,
            bound,
            gale,
        })
    }

    /// Pushes a frame, and looks the function up again for each. That also finds out about code
    /// that is gone before there is a frame to clean up.
    #[inline(always)]
    pub(super) fn push(&self, vm: &mut Vm, args: &[Value], purpose: u16) -> Result<(), JsError> {
        if vm.frames.len() >= MAX_CALL_DEPTH {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        let Some(target) = find_direct(vm, self.closure) else {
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
        self.invoke(vm, host, args)
    }

    /// Runs `body` in a Gale session when `self` is an unbound compiled callback.
    pub(crate) fn with_gale_session<T>(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        argc: usize,
        body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, &GaleSession) -> T,
    ) -> Option<T> {
        let gale = self.direct.as_ref()?.gale.as_ref()?;
        vm.gale_with_session(gale, host, argc, body)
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
        if let Some(gale) = &direct.gale
            && let Some(result) = vm.gale_run_callback(gale, host, args)
        {
            return result;
        }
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
/// Avoids saving and restoring active-frame cells on every callback iteration.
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
    driver::pop_frames(vm, callers);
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
        return false;
    }
    let Some(less) = negative_fast(value) else {
        return false;
    };
    let Some(rounds) = super::rounds::enter_fast_round(vm) else {
        return false;
    };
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

/// Returns the direction of a comparator that is exactly `a - b` or `b - a`.
fn numeric_sub_direction(vm: &Vm, chunk: ChunkId) -> Option<bool> {
    use crate::compiler::bytecode::{
        ChunkFlags, Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op,
    };
    let body = vm.chunks.get(chunk)?.as_resident()?;
    if body.body_start() != 0
        || body.param_count < 2
        || body.flags.has(
            ChunkFlags::GENERATOR
                | ChunkFlags::ASYNC
                | ChunkFlags::CONSTRUCTOR
                | ChunkFlags::DERIVED_CTOR
                | ChunkFlags::BOUND,
        )
        || body.code.len() < 2
    {
        return None;
    }
    let (w0, w1) = (body.code[0], body.code[1]);
    if decode_op(w0) != Opcode::Sub || decode_op(w1) != Opcode::Return || decode_bx(w1) != 0 {
        return None;
    }
    let dst = decode_a(w0);
    if decode_a(w1) != dst {
        return None;
    }
    match (decode_b(w0), decode_c(w0)) {
        (1, 2) => Some(true),
        (2, 1) => Some(false),
        _ => None,
    }
}

/// Returns the property and direction of `(a, b) => a.prop - b.prop` or `b.prop - a.prop`.
fn numeric_prop_sub_direction(vm: &Vm, chunk: ChunkId) -> Option<(crate::atom::Atom, bool)> {
    use crate::compiler::bytecode::{
        ChunkFlags, Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op,
    };
    let body = vm.chunks.get(chunk)?.as_resident()?;
    if body.body_start() != 0
        || body.param_count < 2
        || body.flags.has(
            ChunkFlags::GENERATOR
                | ChunkFlags::ASYNC
                | ChunkFlags::CONSTRUCTOR
                | ChunkFlags::DERIVED_CTOR
                | ChunkFlags::BOUND,
        )
        || !body.handlers().is_empty()
        || body.code.len() != 4
    {
        return None;
    }
    let code = &body.code;
    let (w0, w1, w2, w3) = (code[0], code[1], code[2], code[3]);
    if decode_op(w0) != Opcode::GetPropIc
        || decode_op(w1) != Opcode::GetPropIc
        || decode_op(w2) != Opcode::Sub
        || decode_op(w3) != Opcode::Return
        || decode_bx(w3) != 0
    {
        return None;
    }
    let dst = decode_a(w2);
    if decode_a(w3) != dst {
        return None;
    }
    let (obj0, obj1) = (decode_b(w0), decode_b(w1));
    if !matches!((obj0, obj1), (1, 2) | (2, 1)) {
        return None;
    }
    let (t0, t1) = (decode_a(w0), decode_a(w1));
    if t0 == t1 || t0 == obj1 {
        return None;
    }
    let atom0 = body.ic_atom(usize::from(decode_c(w0)))?;
    let atom1 = body.ic_atom(usize::from(decode_c(w1)))?;
    if atom0 != atom1 || atom0.is_invalid() || super::super::call_cold::is_private_atom(atom0) {
        return None;
    }
    let (from_first, from_second) = if obj0 == 1 { (t0, t1) } else { (t1, t0) };
    let (lhs, rhs) = (decode_b(w2), decode_c(w2));
    let asc = if lhs == from_first && rhs == from_second {
        true
    } else if lhs == from_second && rhs == from_first {
        false
    } else {
        return None;
    };
    Some((atom0, asc))
}

/// Reads a finite numeric own data property from each object, or `None` to fall back.
fn extract_own_numeric_keys(
    vm: &Vm,
    values: &[Value],
    atom: crate::atom::Atom,
) -> Option<SmallVec<[(f64, Value); 16]>> {
    let mut keys: SmallVec<[(f64, Value); 16]> = SmallVec::new();
    let mut cached: Option<(crate::value::ShapeId, u16)> = None;
    for &value in values {
        let id = value.as_object()?;
        let header = vm.heap.header(id);
        if !matches!(
            header.kind,
            crate::heap::ObjectKind::Ordinary | crate::heap::ObjectKind::Array
        ) {
            return None;
        }
        let shape = header.shape;
        let offset = if let Some((cached_shape, cached_offset)) = cached
            && shape == cached_shape
        {
            cached_offset
        } else {
            if !shape.is_dynamic() {
                return None;
            }
            let slot = vm.heap.shapes.lookup(shape, atom)?;
            if slot.flags.is_accessor() {
                return None;
            }
            cached = Some((shape, slot.offset));
            slot.offset
        };
        let stored = super::super::property::read_own_slot(vm, id, header, offset);
        let num = if stored.is_i32() {
            f64::from(stored.as_i32_unchecked())
        } else if stored.is_f64() {
            let f = stored.as_f64_unchecked();
            if !f.is_finite() {
                return None;
            }
            f
        } else {
            return None;
        };
        keys.push((num, value));
    }
    Some(keys)
}

#[inline]
fn key_order(left: f64, right: f64) -> core::cmp::Ordering {
    left.partial_cmp(&right)
        .unwrap_or(core::cmp::Ordering::Equal)
}

/// Sorts pure-numeric `(a, b) => a - b` or `(a, b) => a.k - b.k` directly in Rust.
fn try_sort_numeric_fast(
    vm: &mut Vm,
    chunk: ChunkId,
    values: &mut Vec<Value>,
) -> Result<bool, JsError> {
    if values.len() < 2 || (vm.fuel != u64::MAX && values.len() < 8) {
        return Ok(false);
    }
    if let Some(asc) = numeric_sub_direction(vm, chunk) {
        let mut all_number = true;
        let mut all_i32 = true;
        let mut all_f64 = true;
        for &value in values.iter() {
            if !value.is_number() {
                all_number = false;
                break;
            }
            let int = value.is_i32();
            all_i32 &= int;
            all_f64 &= !int;
        }
        if all_number {
            let n = values.len() as u64;
            let log2 = u64::from(usize::BITS - values.len().leading_zeros());
            vm.charge_work(ELEMENT_ACCESS_WORK.saturating_mul(n.saturating_mul(log2)))?;
            if all_i32 {
                if asc {
                    values.sort_unstable_by_key(|a| a.as_i32_unchecked());
                } else {
                    values.sort_unstable_by_key(|a| core::cmp::Reverse(a.as_i32_unchecked()));
                }
                return Ok(true);
            }
            let cmp = |left: Value, right: Value| -> Result<core::cmp::Ordering, JsError> {
                let l = if all_f64 {
                    left.as_f64_unchecked()
                } else if left.is_i32() {
                    f64::from(left.as_i32_unchecked())
                } else {
                    left.as_f64_unchecked()
                };
                let r = if all_f64 {
                    right.as_f64_unchecked()
                } else if right.is_i32() {
                    f64::from(right.as_i32_unchecked())
                } else {
                    right.as_f64_unchecked()
                };
                let d = if asc { l - r } else { r - l };
                Ok(if d < 0.0 {
                    core::cmp::Ordering::Less
                } else if d > 0.0 {
                    core::cmp::Ordering::Greater
                } else {
                    core::cmp::Ordering::Equal
                })
            };
            crate::builtins::sort::power_sort_values(values, cmp)?;
            return Ok(true);
        }
    }
    if values.len() >= 4
        && let Some((atom, asc)) = numeric_prop_sub_direction(vm, chunk)
        && let Some(mut keyed) = extract_own_numeric_keys(vm, values, atom)
    {
        let n = values.len() as u64;
        let log2 = u64::from(usize::BITS - values.len().leading_zeros());
        vm.charge_work(ELEMENT_ACCESS_WORK.saturating_mul(n.saturating_mul(log2)))?;
        let in_order = keyed.windows(2).all(|pair| {
            let order = key_order(pair[0].0, pair[1].0);
            if asc {
                order != core::cmp::Ordering::Greater
            } else {
                order != core::cmp::Ordering::Less
            }
        });
        if in_order {
            return Ok(true);
        }
        if asc {
            keyed.sort_by(|left, right| key_order(left.0, right.0));
        } else {
            keyed.sort_by(|left, right| key_order(right.0, left.0));
        }
        for (slot, (_, value)) in values.iter_mut().zip(keyed) {
            *slot = value;
        }
        return Ok(true);
    }
    Ok(false)
}

fn run_sort_driver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    direct: &Direct,
    values: &mut Vec<Value>,
    callers: usize,
) -> Result<(), JsError> {
    if direct.bound.is_empty() && try_sort_numeric_fast(vm, direct.chunk, values)? {
        return Ok(());
    }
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

    if let Some(gale) = &direct.gale
        && direct.bound.is_empty()
    {
        let mut left = first_left;
        let mut right = first_right;
        let mut fell_back = false;
        let session_res = guard
            .vm
            .gale_with_session(gale, host, 2, |vm, host, session| {
                loop {
                    if vm.fuel != u64::MAX {
                        charge_order_work(vm)?;
                    }
                    let Some(res) = vm.gale_call_2(session, host, left, right) else {
                        fell_back = true;
                        return Ok(());
                    };
                    let result = res?;
                    let less = match negative_fast(result) {
                        Some(less) => less,
                        None => {
                            let base = vm.enter_roots();
                            vm.root_temp(result);
                            let n = to_num(vm, host, result);
                            vm.exit_roots(base);
                            n? < 0.0
                        }
                    };
                    let mut pair = [Value::UNDEFINED; 2];
                    let more = vm
                        .active_sort
                        .as_deref_mut()
                        .is_some_and(|sort| sort.machine.step_into(less, &mut pair));
                    if !more {
                        return Ok(());
                    }
                    left = pair[0];
                    right = pair[1];
                }
            });
        if let Some(result) = session_res {
            result?;
            if !fell_back {
                if let Some(sort) = guard.vm.active_sort.as_deref_mut() {
                    *values = sort.machine.take_values();
                }
                return Ok(());
            }
            if guard.vm.fuel != u64::MAX {
                charge_order_work(guard.vm)?;
            }
            direct.push(guard.vm, &[left, right], FRAME_IS_ROUND)?;
            driver::sync_frame(guard.vm, driver::ActiveKind::Sort);
        } else {
            if guard.vm.fuel != u64::MAX {
                charge_order_work(guard.vm)?;
            }
            direct.push(guard.vm, &[first_left, first_right], FRAME_IS_ROUND)?;
            driver::sync_frame(guard.vm, driver::ActiveKind::Sort);
        }
    } else {
        if guard.vm.fuel != u64::MAX {
            charge_order_work(guard.vm)?;
        }
        direct.push(guard.vm, &[first_left, first_right], FRAME_IS_ROUND)?;
        driver::sync_frame(guard.vm, driver::ActiveKind::Sort);
    }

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
