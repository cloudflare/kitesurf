// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that a built-in calls once per element. A typical one is so short that checking
//! it before every call costs more than running it, so the built-in checks it once.

use core::cmp::Ordering;

use smallvec::SmallVec;

use crate::builtins::to_num;
use crate::compiler::bytecode::Entry;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::frame::{
    FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GENERATOR,
    FRAME_IS_GUARDED, FRAME_IS_INVOKE, FRAME_IS_ROUND, MAX_CALL_DEPTH,
};
use super::super::{NATIVE_WORK_PER_STEP, Vm, VmRunGuard};
use super::start::{Place, find_plain, pass, push, rewind};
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
    closure: ObjectId,
    chunk: ChunkId,
    this: Value,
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
pub(super) fn missing_code(vm: &Vm, callee: Value) -> JsError {
    let chunk = callee.as_object().and_then(|id| closure_chunk(vm, id));
    chunk
        .and_then(|chunk| body_of(vm, chunk).err())
        .unwrap_or_else(|| JsError::new(ErrorKind::InternalError, ERR_NO_CHUNK))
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
        Some(Self {
            closure,
            chunk: target.chunk,
            this: constant_receiver(vm, target.entry, this)?,
            bound,
        })
    }

    /// Pushes a frame, and looks the function up again for each. That also finds out about code
    /// that is gone before there is a frame to clean up.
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

    /// Compares two values for a sort. Nothing else runs between two comparisons, so the frame
    /// of one stays for the next, which then only has to replace the arguments.
    #[inline(never)]
    pub(crate) fn order(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        left: Value,
        right: Value,
    ) -> Result<Ordering, JsError> {
        let args = [left, right];
        let result = match &self.direct {
            Some(direct) if direct.bound.is_empty() => {
                if vm.frames.len() > self.callers {
                    rewind(vm, args.len());
                    pass(vm, vm.top_reg_base(), direct.this, args);
                } else {
                    direct.push(vm, args, FRAME_IS_ROUND)?;
                }
                run(vm, host)?
            }
            _ => self.invoke(vm, host, args)?,
        };
        if let Some(order) = result.as_i32() {
            return Ok(order.cmp(&0));
        }
        if !result.is_number() {
            // The conversion can run code of the page, which must not find the function on the
            // stack after it has returned.
            self.release(vm);
        }
        let number = to_num(vm, host, result)?;
        Ok(number.partial_cmp(&0.0).unwrap_or(Ordering::Equal))
    }

    /// Removes the frame that `order` has kept. A frame whose code could not be run is still there
    /// as well, and nothing else would remove it.
    fn release(&self, vm: &mut Vm) {
        while vm.frames.len() > self.callers {
            pop_frame_for_unwind(vm);
        }
    }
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

/// Drops the frame of a function that Rust has called, unless its return needs more work. Such
/// a frame starts after the registers of its caller, so nothing there has to be restored.
#[inline]
pub(crate) fn finish_invoked(vm: &mut Vm) -> bool {
    const OTHER: u16 = FRAME_IS_ENTRY
        | FRAME_IS_GENERATOR
        | FRAME_IS_CONSTRUCT
        | FRAME_HAS_COLD
        | FRAME_HAS_PARKED;
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    if frame.flags & (OTHER | FRAME_IS_INVOKE) != FRAME_IS_INVOKE
        || vm.open_upvals_top > frame.reg_base
    {
        return false;
    }
    // A sort goes on with the same frame, see `Callback::order`. Its next comparison only has to
    // replace the arguments.
    if !frame.has_flag(FRAME_IS_ROUND) {
        vm.frames.pop();
    }
    true
}
