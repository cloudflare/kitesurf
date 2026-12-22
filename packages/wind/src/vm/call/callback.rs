// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that a built-in calls once per element. A typical one is so short that checking
//! it before every call costs more than running it, so the built-in checks it once.

use smallvec::SmallVec;

use crate::compiler::bytecode::Entry;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::frame::{
    FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GENERATOR, FRAME_IS_INVOKE,
};
use super::super::{Vm, VmRunGuard};
use super::start::find_plain;
use super::{forward, push_invoke_frame};

/// A function together with the receiver of all its calls. Built-ins get one from
/// `with_callback`, whose guard covers every call that is made with it.
pub(crate) struct Callback {
    callee: Value,
    this: Value,
    direct: Option<Direct>,
}

/// A function whose calls need a frame and nothing else. Generators, async functions, classes,
/// proxies and native functions do more, and leave each call to `call_value`.
struct Direct {
    closure: ObjectId,
    chunk: ChunkId,
    this: Value,
    bound: SmallVec<[Value; 8]>,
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
        if target.entry.has(Entry::CONVERTS_THIS) && !this.is_object() {
            // A sloppy function gets a new wrapper of a primitive receiver in every call.
            // That takes an allocation, which `call_value` already does.
            if !this.is_nullish() {
                return None;
            }
            this = vm
                .global_object
                .map_or(Value::UNDEFINED, Value::from_object);
        }
        Some(Self {
            closure,
            chunk: target.chunk,
            this,
            bound,
        })
    }

    #[inline]
    fn push(&self, vm: &mut Vm, args: &[Value]) -> Result<(), JsError> {
        // The embedder may evict the code between two calls, as no frame keeps it then. So
        // every call looks the function up again, and reports that before it pushes a frame.
        let (closure, chunk, this) = (self.closure, self.chunk, self.this);
        if self.bound.is_empty() {
            return push_invoke_frame(vm, closure, chunk, this, args);
        }
        let mut all = self.bound.clone();
        all.extend_from_slice(args);
        push_invoke_frame(vm, closure, chunk, this, &all)
    }
}

impl Callback {
    /// Calls the function. The arguments need no roots, but whatever the caller still uses
    /// afterwards does, because the function may drop the last reference to it.
    #[inline]
    pub(crate) fn call<const N: usize>(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: [Value; N],
    ) -> Result<Value, JsError> {
        self.run(vm, host, &args)
    }

    /// Does the same for a replacer, which gets one argument for each group of its pattern. If
    /// `call` used this, all callbacks would share one large function.
    pub(crate) fn call_all(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.run(vm, host, args)
    }

    #[inline(always)]
    fn run(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let Some(direct) = &self.direct else {
            return vm.call_value(self.callee, self.this, args, host);
        };
        vm.clear_pending_thrown();
        let roots = vm.heap.roots.len();
        direct.push(vm, args)?;
        let result = vm.run_top_frame(host);
        vm.heap.roots.truncate(roots);
        result
    }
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
    let frames = vm.frames.len();
    let mut guard = LoopGuard {
        run: VmRunGuard::new(vm, frames),
        entered,
    };
    let result = body(guard.run.vm, host, &callback);
    guard.run.armed = false;
    drop(guard);
    vm.exit_roots(base);
    result
}

/// Drops the frame of a function that Rust has called, unless its return needs more work. Such
/// a frame starts after the registers of its caller, so nothing there has to be restored.
#[inline]
pub(crate) fn finish_invoked(vm: &mut Vm) -> bool {
    const OTHER: u16 = FRAME_IS_ENTRY | FRAME_IS_GENERATOR | FRAME_IS_CONSTRUCT | FRAME_HAS_COLD;
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    if frame.flags & (OTHER | FRAME_IS_INVOKE) != FRAME_IS_INVOKE
        || vm.open_upvals_top > frame.reg_base
    {
        return false;
    }
    vm.frames.pop();
    true
}
