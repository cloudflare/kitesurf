// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Script evaluation, host-to-JS call entrypoints, and unwind-safe run guards.
//! Keeps trampoline execution and panic cleanup isolated from `Vm` state layout.

use alloc::string::String;
use alloc::vec::Vec;

use crate::compiler::bytecode::{SourceText, source_text_from_string};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{ChunkId, UpvalId, Value};

use super::frame::{CallFrame, CallFrameCold, PendingCompletion};
#[cfg(any(test, debug_assertions))]
use super::raw_check;
use super::upvalue::OpenUpvalue;
use super::{RunStep, Vm, call, exception, ext, slot};

/// Prepared classic script before execution: either evaluated as a data script or compiled
/// into a chunk so callers owning the input text can drop it before running the chunk.
#[derive(Clone, Copy, Debug)]
pub enum PreparedScript {
    Value(Value),
    Chunk(ChunkId),
}

impl Vm {
    /// Parses, compiles, and executes a script source string.
    pub fn eval_source(
        &mut self,
        src: &str,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.eval_source_named(host, src, None)
    }

    /// Runs harness setup with hidden engine globals visible, then marks its chunks as engine code.
    pub fn with_harness_globals<T>(&mut self, f: impl FnOnce(&mut Vm) -> T) -> T {
        self.installing_builtins = true;
        let result = f(self);
        self.chunks.mark_builtins();
        self.installing_builtins = false;
        result
    }

    /// Suspends the current execution state while running `f`, keeping suspended values rooted.
    /// Restores frames, registers, active-frame cells, and checked pointer state even on unwind.
    pub fn with_suspended_exec_state<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.drop_unused_registers();
        let root_len = self.heap.roots.len();
        let root_frames = self.heap.roots.frame_len();
        self.heap.roots.push_frame();
        self.root_suspended_exec_state();
        #[cfg(any(test, debug_assertions))]
        let raw_saved = raw_check::capture();
        #[cfg(any(test, debug_assertions))]
        raw_check::restore_exact(raw_check::SavedState::EMPTY);
        self.suspended_exec_depth = self
            .suspended_exec_depth
            .checked_add(1)
            .expect("suspended execution depth overflow");
        self.regs_limit = 0;
        let frames = core::mem::take(&mut self.frames);
        let cold_frames = core::mem::take(&mut self.cold_frames);
        let cold_frames_free = core::mem::take(&mut self.cold_frames_free);
        let regs = core::mem::take(&mut self.regs);
        let handle_stack = core::mem::take(&mut self.handle_stack);
        let open_upvals = core::mem::take(&mut self.open_upvals);
        let open_upvals_top = core::mem::replace(&mut self.open_upvals_top, 0);
        let open_for_slot = core::mem::take(&mut self.open_for_slot);
        let pending_error = self.pending_error.take();
        let pending_throw = self.pending_throw.take();
        let pending_thrown_value = self.pending_thrown_value.take();
        let pending_thrown_error = self.pending_thrown_error.take();
        let guard = SuspendedExecGuard {
            vm: self,
            frames,
            cold_frames,
            cold_frames_free,
            regs,
            handle_stack,
            open_upvals,
            open_upvals_top,
            open_for_slot,
            pending_error,
            pending_throw,
            pending_thrown_value,
            pending_thrown_error,
            root_len,
            root_frames,
            #[cfg(any(test, debug_assertions))]
            raw_saved,
        };
        slot::with_active_frame_guard(|| {
            slot::set_active_frame(0, 0, 0, 0);
            f(guard.vm)
        })
    }

    fn root_suspended_exec_state(&mut self) {
        for &value in self.regs.iter().chain(&self.handle_stack) {
            self.heap.roots.push(value);
        }
        for frame in &self.frames {
            self.heap.roots.push(Value::from_object(frame.closure()));
        }
        for cold in &self.cold_frames {
            self.heap.roots.push(cold.new_target);
            if let Some(id) = cold.arguments_obj {
                self.heap.roots.push(Value::from_object(id));
            }
            if let Some(id) = cold.dynamic_env {
                self.heap.roots.push(Value::from_object(id));
            }
            if let Some(PendingCompletion::Throw(v) | PendingCompletion::Return(v)) =
                &cold.pending_completion
            {
                self.heap.roots.push(*v);
            }
        }
        if let Some(value) = self.pending_throw {
            self.heap.roots.push(value);
        }
        if let Some(value) = self.pending_thrown_value {
            self.heap.roots.push(value);
        }
    }

    /// Collects if due and either fast-paths a data script or compiles `source` with `url`.
    /// Callers owning `source` can drop it before running the chunk with `run_script_chunk`.
    pub fn prepare_script_named(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: &str,
        url: Option<&str>,
    ) -> Result<PreparedScript, JsError> {
        self.check_runnable()?;
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        vm.collect_if_due(host, source.len());
        if let Some(result) = ext::data_script::try_eval_data_script(vm, host, source) {
            guard.disarm();
            return result.map(PreparedScript::Value);
        }
        let first = vm.chunks.mark();
        let compiled = crate::vm::lazy::compile_script_chunk(vm, source);
        if let Ok(chunk) = compiled {
            if let Some(url) = url {
                vm.set_source_url(first, url);
            }
            let limit = vm.check_limits(host);
            guard.disarm();
            if let Some(error) = limit {
                return Err(error);
            }
            return Ok(PreparedScript::Chunk(chunk));
        }
        guard.disarm();
        Err(compiled.unwrap_err())
    }

    /// Collects if due and either fast-paths a data script or compiles `source` with `url`.
    /// Shares `source` with `LazyStore` and `ChunkArena` without copying or freeing its buffer.
    pub fn prepare_script_shared(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: &SourceText,
        url: Option<&str>,
    ) -> Result<PreparedScript, JsError> {
        self.check_runnable()?;
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        vm.collect_if_due(host, source.len());
        if let Some(result) = ext::data_script::try_eval_data_script(vm, host, source) {
            guard.disarm();
            return result.map(PreparedScript::Value);
        }
        let first = vm.chunks.mark();
        let compiled = crate::vm::lazy::compile_script_chunk_shared(vm, source);
        if let Ok(chunk) = compiled {
            if let Some(url) = url {
                vm.set_source_url(first, url);
            }
            let limit = vm.check_limits(host);
            guard.disarm();
            if let Some(error) = limit {
                return Err(error);
            }
            return Ok(PreparedScript::Chunk(chunk));
        }
        guard.disarm();
        Err(compiled.unwrap_err())
    }

    /// Runs a compiled top-level script chunk with the realm's global object as `this`.
    /// Pairs with `prepare_script_named` so callers can drop the input text before execution.
    pub fn run_script_chunk(
        &mut self,
        chunk: ChunkId,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.check_runnable()?;
        let this = self
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        self.execute_chunk(chunk, this, &[], host)
    }

    /// Parses, compiles, and executes a script with an optional source URL.
    pub fn eval_source_named(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: &str,
        url: Option<&str>,
    ) -> Result<Value, JsError> {
        match self.prepare_script_named(host, source, url)? {
            PreparedScript::Value(value) => Ok(value),
            PreparedScript::Chunk(chunk) => self.run_script_chunk(chunk, host),
        }
    }

    /// Parses, compiles, and executes an owned script without copying its source buffer.
    /// Moves `source` into one shared `SourceText` before parsing so no second copy or hole exists.
    pub fn eval_source_named_owned(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: String,
        url: Option<&str>,
    ) -> Result<Value, JsError> {
        let text = source_text_from_string(source);
        let prepared = self.prepare_script_shared(host, &text, url)?;
        drop(text);
        match prepared {
            PreparedScript::Value(value) => Ok(value),
            PreparedScript::Chunk(chunk) => self.run_script_chunk(chunk, host),
        }
    }

    /// Runs an entry chunk with `this` and `args` until it returns.
    pub fn execute_chunk(
        &mut self,
        chunk: ChunkId,
        this: Value,
        args: &[Value],
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.check_runnable()?;
        self.clear_pending_thrown();
        let base = self.enter_roots();
        self.root_temp(this);
        for &arg in args {
            self.root_temp(arg);
        }
        let outcome = call::push_entry_frame(self, chunk, this, args);
        self.exit_roots(base);
        outcome?;
        self.run_to_completion(host)
    }

    /// Calls any callable value from Rust, running JS callees to completion.
    pub fn call_value(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.call_value_weighted(callee, this, args, host, 1)
    }

    /// Calls a value from Rust with the stack weight of the entry it crosses.
    pub(crate) fn call_value_weighted(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        host: &mut dyn HostHooks<Vm>,
        weight: u32,
    ) -> Result<Value, JsError> {
        self.check_runnable()?;
        self.clear_pending_thrown();
        let base = self.enter_roots();
        self.root_temp(callee);
        self.root_temp(this);
        for &arg in args {
            self.root_temp(arg);
        }
        let host_depth = self.heap.host_root_depth;
        self.heap.host_root_depth = 0;
        let outcome = call::call_value_inner(self, host, callee, this, args, weight);
        self.heap.host_root_depth = host_depth;
        self.exit_roots(base);
        let outcome = outcome.map(|value| self.keep_value(value));
        self.stress_collect(host);
        if outcome.is_ok() {
            self.clear_pending_thrown();
        }
        outcome
    }

    /// Runs the tier-up trampoline until the current entry completes.
    pub fn run_to_completion(&mut self, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        self.check_runnable()?;
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::NestedRun);
        self.clear_pending_thrown();
        let callers = self.frames.len().saturating_sub(1);
        let mut guard = VmRunGuard::new(self, callers);
        let result = if callers > 0 {
            let Some(native_guard) = super::stack_guard::NativeCallGuard::enter(guard.vm) else {
                call::pop_frame_for_unwind(guard.vm);
                guard.armed = false;
                return Err(crate::error::range_error(
                    "Maximum call stack size exceeded",
                ));
            };
            native_guard.vm.run_top_frame(host)
        } else {
            guard.vm.run_top_frame(host)
        };
        guard.armed = false;
        result
    }

    /// Runs the current invoke frame when the caller already holds a `NativeCallGuard`.
    pub(crate) fn run_to_completion_guarded(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.check_runnable()?;
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::NestedRun);
        self.clear_pending_thrown();
        let callers = self.frames.len().saturating_sub(1);
        let mut guard = VmRunGuard::new(self, callers);
        let result = guard.vm.run_top_frame(host);
        guard.armed = false;
        result
    }

    /// Runs the frame pushed last until it returns or throws. The caller holds the guard that
    /// cleans up after a panic, because one guard can cover many calls.
    #[inline]
    pub(super) fn run_top_frame(&mut self, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        self.safe_point(host);
        if self.is_terminated() {
            return Err(self.take_failure(host));
        }
        loop {
            let RunStep::Return(value) = self.run_bytecode(host) else {
                continue;
            };
            if self.has_failure() {
                return Err(self.take_failure(host));
            }
            self.clear_pending_thrown();
            return Ok(value);
        }
    }

    #[cold]
    pub(super) fn take_failure(&mut self, host: &mut dyn HostHooks<Vm>) -> JsError {
        if let Some(error) = self.terminated_error() {
            self.pending_throw = None;
            self.pending_error = None;
            self.clear_pending_thrown();
            return error;
        }
        let thrown = self.pending_throw.take();
        if let Some(error) = self.pending_error.take() {
            self.clear_pending_thrown();
            return error;
        }
        exception::thrown_to_error(self, host, thrown.unwrap_or(Value::UNDEFINED))
    }
}

struct SuspendedExecGuard<'a> {
    vm: &'a mut Vm,
    frames: Vec<CallFrame>,
    cold_frames: Vec<CallFrameCold>,
    cold_frames_free: Vec<u16>,
    regs: Vec<Value>,
    handle_stack: Vec<Value>,
    open_upvals: Vec<OpenUpvalue>,
    open_upvals_top: u32,
    open_for_slot: Vec<Option<UpvalId>>,
    pending_error: Option<JsError>,
    pending_throw: Option<Value>,
    pending_thrown_value: Option<Value>,
    pending_thrown_error: Option<JsError>,
    root_len: usize,
    root_frames: usize,
    #[cfg(any(test, debug_assertions))]
    raw_saved: raw_check::SavedState,
}

impl Drop for SuspendedExecGuard<'_> {
    fn drop(&mut self) {
        self.vm.frames = core::mem::take(&mut self.frames);
        self.vm.cold_frames = core::mem::take(&mut self.cold_frames);
        self.vm.cold_frames_free = core::mem::take(&mut self.cold_frames_free);
        self.vm.regs = core::mem::take(&mut self.regs);
        self.vm.regs_limit = self.vm.regs.len();
        self.vm.handle_stack = core::mem::take(&mut self.handle_stack);
        self.vm.open_upvals = core::mem::take(&mut self.open_upvals);
        self.vm.open_upvals_top = self.open_upvals_top;
        self.vm.open_for_slot = core::mem::take(&mut self.open_for_slot);
        self.vm.pending_error = self.pending_error.take();
        self.vm.pending_throw = self.pending_throw.take();
        self.vm.pending_thrown_value = self.pending_thrown_value.take();
        self.vm.pending_thrown_error = self.pending_thrown_error.take();
        self.vm.suspended_exec_depth -= 1;
        #[cfg(any(test, debug_assertions))]
        raw_check::restore_exact(self.raw_saved);
        self.vm.heap.roots.restore(self.root_len, self.root_frames);
    }
}

/// Unwind-safety guard restoring frame and root state on a Rust panic.
pub struct VmRunGuard<'a> {
    pub(super) vm: &'a mut Vm,
    frames_len: usize, // without the frames that the guarded code pushes
    handle_len: usize,
    root_len: usize,
    root_frames: usize,
    pub(super) armed: bool,
}

impl<'a> VmRunGuard<'a> {
    pub(super) fn new(vm: &'a mut Vm, frames_len: usize) -> Self {
        let handle_len = vm.handle_stack.len();
        let root_len = vm.heap.roots.len();
        let root_frames = vm.heap.roots.frame_len();
        Self {
            vm,
            frames_len,
            handle_len,
            root_len,
            root_frames,
            armed: true,
        }
    }

    /// Runs \`f\` so that a panic in it leaves no frames behind. Embedders keep the VM after a
    /// panic, and frames that never finish would stop every later microtask checkpoint.
    pub(crate) fn run<T>(vm: &'a mut Vm, f: impl FnOnce(&mut Vm) -> T) -> T {
        let frames = vm.frames.len();
        let mut guard = Self::new(vm, frames);
        let result = f(guard.vm);
        guard.armed = false;
        result
    }

    /// Runs `f` for a frame already on `vm.frames`, unwinding that frame too on panic.
    /// Avoids the off-by-one frame leak of `run` when the caller pushed the frame beforehand.
    pub(crate) fn run_with_top<T>(vm: &'a mut Vm, f: impl FnOnce(&mut Vm) -> T) -> T {
        let callers = vm.frames.len().saturating_sub(1);
        let mut guard = Self::new(vm, callers);
        let result = f(guard.vm);
        guard.armed = false;
        result
    }
}

impl Drop for VmRunGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        while self.vm.frames.len() > self.frames_len {
            call::pop_frame_after_panic(self.vm);
        }
        // A function further down can own more registers than the one that is on top now, which
        // got its own in the middle of those.
        self.vm.drop_unused_registers();
        self.vm.handle_stack.truncate(self.handle_len);
        self.vm.heap.roots.restore(self.root_len, self.root_frames);
        self.vm.clear_pending();
        self.vm.poison();
    }
}
