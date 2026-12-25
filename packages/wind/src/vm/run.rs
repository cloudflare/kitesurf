// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Script evaluation, host-to-JS call entrypoints, and unwind-safe run guards.
//! Keeps trampoline execution and panic cleanup isolated from `Vm` state layout.

use crate::compiler::bytecode::{SourceText, source_text_from_string};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{ChunkId, Value};

use super::{RunStep, Vm, call, cold_ops, exception};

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

    /// Collects if due and either fast-paths a data script or compiles `source` with `url`.
    /// Callers owning `source` can drop it before running the chunk with `run_script_chunk`.
    pub fn prepare_script_named(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: &str,
        url: Option<&str>,
    ) -> Result<PreparedScript, JsError> {
        self.collect_if_due(host, source.len());
        if let Some(result) = cold_ops::data_script::try_eval_data_script(self, host, source) {
            self.note_memory();
            return result.map(PreparedScript::Value);
        }
        let first = self.chunks.mark();
        let chunk = crate::vm::lazy::compile_script_chunk(self, source)?;
        if let Some(url) = url {
            self.chunks.set_source_url(first, url);
        }
        Ok(PreparedScript::Chunk(chunk))
    }

    /// Collects if due and either fast-paths a data script or compiles `source` with `url`.
    /// Shares `source` with `LazyStore` and `ChunkArena` without copying or freeing its buffer.
    pub fn prepare_script_shared(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        source: &SourceText,
        url: Option<&str>,
    ) -> Result<PreparedScript, JsError> {
        self.collect_if_due(host, source.len());
        if let Some(result) = cold_ops::data_script::try_eval_data_script(self, host, source) {
            self.note_memory();
            return result.map(PreparedScript::Value);
        }
        let first = self.chunks.mark();
        let chunk = crate::vm::lazy::compile_script_chunk_shared(self, source)?;
        if let Some(url) = url {
            self.chunks.set_source_url(first, url);
        }
        Ok(PreparedScript::Chunk(chunk))
    }

    /// Runs a compiled top-level script chunk with the realm's global object as `this`.
    /// Pairs with `prepare_script_named` so callers can drop the input text before execution.
    pub fn run_script_chunk(
        &mut self,
        chunk: ChunkId,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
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
        let _input = super::memory::Held::input(source.len());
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
        let _held = super::memory::Held::source_text(&text);
        let prepared = self.prepare_script_shared(host, &text, url)?;
        drop(_held);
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
        self.clear_pending_thrown();
        let base = self.enter_roots();
        self.root_temp(callee);
        self.root_temp(this);
        for &arg in args {
            self.root_temp(arg);
        }
        let outcome = call::call_value_inner(self, host, callee, this, args, weight);
        self.exit_roots(base);
        if outcome.is_ok() {
            self.clear_pending_thrown();
        }
        outcome
    }

    /// Runs the tier-up trampoline until the current entry completes.
    pub fn run_to_completion(&mut self, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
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
        loop {
            let RunStep::Return(value) = self.run_bytecode(host) else {
                continue;
            };
            if self.pending_error.is_some() || self.pending_throw.is_some() {
                return Err(self.take_failure(host));
            }
            self.clear_pending_thrown();
            return Ok(value);
        }
    }

    #[cold]
    pub(super) fn take_failure(&mut self, host: &mut dyn HostHooks<Vm>) -> JsError {
        let thrown = self.pending_throw.take();
        if let Some(error) = self.pending_error.take() {
            self.clear_pending_thrown();
            return error;
        }
        exception::thrown_to_error(self, host, thrown.unwrap_or(Value::UNDEFINED))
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
    }
}
