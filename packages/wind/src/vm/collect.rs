// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use super::Vm;
use super::frame::{
    CLEAR_ON_RETURN, FRAME_IS_ASYNC, FRAME_IS_ENTRY, FRAME_IS_GENERATOR, FRAME_IS_INVOKE,
    FRAME_IS_ROUND, FRAME_IS_SUPER, FRAME_IS_TRAP, MAX_CALL_DEPTH, METHOD_GET_DST,
    PROMISE_EXEC_DST, PendingCompletion,
};
use crate::compiler::bytecode::{Opcode, decode_a, decode_op};
use crate::gc::GcStats;
use crate::host::HostHooks;
use crate::value::Value;

/// Collects roots for a young collection without checking each value at every call site.
struct Roots<'a> {
    values: &'a mut Vec<Value>,
    heap: &'a crate::heap::Heap,
}

impl Roots<'_> {
    #[inline(always)]
    fn add(&mut self, value: Value) {
        if !value.is_gc_managed() {
            return;
        }
        if cfg!(test) || !self.heap.is_settled(value) {
            self.values.push(value);
        }
    }
}

#[cfg(test)]
mod tests;

impl Vm {
    /// Marks active JS frames so returning drops stale register roots before reuse.
    /// Skips frames whose `ret_dst` carries other data or that return via Rust paths.
    pub(super) fn mark_frames_for_clear(&mut self) {
        const SKIP: u16 =
            FRAME_IS_GENERATOR | FRAME_IS_ASYNC | FRAME_IS_ROUND | FRAME_IS_ENTRY | FRAME_IS_INVOKE;
        for frame in &mut self.frames {
            if frame.flags() & SKIP == 0 {
                frame.set_ret_dst(frame.ret_dst() | CLEAR_ON_RETURN);
            }
        }
        self.clear_method_call_slots();
    }

    /// Overwrites stale `CallMethodIc` destination registers with the active callee before GC.
    /// `push_closure_fast` skips that store on hot calls, which can otherwise pin a prior result.
    fn clear_method_call_slots(&mut self) {
        const SKIP_CALLEE: u16 = FRAME_IS_ENTRY
            | FRAME_IS_INVOKE
            | FRAME_IS_ROUND
            | FRAME_IS_GENERATOR
            | FRAME_IS_TRAP
            | FRAME_IS_SUPER;
        for idx in 1..self.frames.len() {
            let caller = self.frames[idx - 1];
            let callee = self.frames[idx];
            let raw_dst = callee.ret_dst();
            if callee.flags() & SKIP_CALLEE != 0
                || raw_dst & (METHOD_GET_DST | PROMISE_EXEC_DST) != 0
            {
                continue;
            }
            let dst = raw_dst & !CLEAR_ON_RETURN;
            let slot = caller.reg_base() + u32::from(dst);
            if callee.reg_base() != slot + 1 || caller.pc() == 0 {
                continue;
            }
            let Some(word) = self
                .chunks
                .get(caller.chunk())
                .and_then(|entry| entry.as_resident())
                .and_then(|body| body.code.get((caller.pc() - 1) as usize))
                .copied()
            else {
                continue;
            };
            if decode_op(word) != Opcode::CallMethodIc || u16::from(decode_a(word)) != dst {
                continue;
            }
            let is_open = self.open_upvals_top > slot
                && self
                    .open_for_slot
                    .get(slot as usize)
                    .is_some_and(Option::is_some);
            if !is_open && let Some(reg) = self.regs.get_mut(slot as usize) {
                *reg = Value::from_object(callee.closure());
            }
        }
    }

    /// Notices a due collection where a function is called, as recursive code never jumps back.
    /// Like at a jump, everything that is still needed has to be in registers or roots.
    #[inline(always)]
    pub(crate) fn safe_point(&mut self, host: &mut dyn HostHooks<Vm>) {
        if self.heap.call_limit() == 0 {
            self.look_at_heap(host);
        }
    }

    #[cold]
    #[inline(never)]
    fn look_at_heap(&mut self, host: &mut dyn HostHooks<Vm>) {
        self.heap.strings.call_limit = MAX_CALL_DEPTH;
        self.heap.ensure_arena_room();
        if self.heap.gc_due() {
            self.collect_due(host);
        }
    }

    /// Makes room for new objects. Usually it is enough to look at the young ones.
    pub(crate) fn collect_due(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        if self.heap.unswept.is_some() {
            self.heap.sweep_step();
            self.clear_collection_caches();
            return GcStats::default();
        }
        if !self.heap.wants_full_collection() {
            return self.collect_young(host);
        }
        self.collect_all(host, false)
    }

    pub(super) fn clear_collection_caches(&mut self) {
        self.proto_cache.bump_root_additions();
        self.name_lists.clear_root_shape_cache();
    }

    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        host.before_gc(self);
        self.drop_unused_registers();
        self.mark_frames_for_clear();
        let mut roots = Vec::new();
        let mut sink = Roots {
            values: &mut roots,
            heap: &self.heap,
        };
        self.visit_data_roots(&mut |value| sink.add(value));
        self.chunks
            .visit_new_constants(&mut |value| sink.add(value));
        #[cfg(test)]
        self.chunks.visit_marked_constants(&mut |value| {
            let is_old = crate::gc::is_old(&self.heap, value);
            assert!(
                is_old,
                "the collector was not told of the constant {value:?}"
            );
            sink.add(value);
        });
        self.chunks.constants_are_marked();
        let stats = crate::gc::collect_young(&mut self.heap, &roots, host);
        self.adopt_texts();
        self.clear_collection_caches();
        stats
    }

    /// All roots of a collection that does not look at code. Then every chunk counts as alive,
    /// and so do its constants.
    pub(super) fn visit_roots(&self, visit: &mut impl FnMut(Value)) {
        self.visit_data_roots(visit);
        self.chunks.visit_constants(visit);
    }

    pub(super) fn visit_data_roots(&self, visit: &mut impl FnMut(Value)) {
        for frame in &self.frames {
            let gen_slot = usize::from(frame.has_flag(FRAME_IS_GENERATOR));
            let start = (frame.reg_base() as usize).saturating_sub(gen_slot);
            let end = (frame.reg_end() as usize).min(self.regs.len());
            for &value in self.regs.get(start..end).unwrap_or(&[]) {
                visit(value);
            }
            visit(Value::from_object(frame.closure()));
        }
        if let Some(frame) = self.parked_gen.parked_frame() {
            let start = (frame.reg_base() as usize).saturating_sub(1);
            let end = (frame.reg_end() as usize).min(self.regs.len());
            for &value in self.regs.get(start..end).unwrap_or(&[]) {
                visit(value);
            }
            visit(Value::from_object(frame.closure()));
        }
        for &value in self.handle_stack.iter().chain(&self.kept_targets) {
            visit(value);
        }
        for cold in &self.cold_frames {
            visit(cold.new_target);
            if let Some(id) = cold.arguments_obj {
                visit(Value::from_object(id));
            }
            if let Some(id) = cold.dynamic_env {
                visit(Value::from_object(id));
            }
            if let Some(PendingCompletion::Throw(value) | PendingCompletion::Return(value)) =
                &cold.pending_completion
            {
                visit(*value);
            }
        }
        if let Some(value) = self.pending_thrown_value {
            visit(value);
        }
        if let Some(value) = self.pending_throw {
            visit(value);
        }
        if let Some(promise) = self.pending_rejection {
            visit(Value::from_object(promise));
        }
        if let Some(global) = self.global_object {
            visit(Value::from_object(global));
        }
        if let Some(registry) = self.symbol_registry {
            visit(Value::from_object(registry));
        }
        for binding in &self.globals {
            visit(binding.value);
        }
        for &value in self
            .hidden_globals
            .values()
            .chain(self.type_names.iter().flatten())
            .chain(self.to_string_tags.iter().flatten())
        {
            visit(value);
        }
        for &value in &self.native_objects {
            visit(value);
        }
        for value in self.host_roots.iter() {
            visit(value);
        }
        for job in self.microtasks.iter().chain(&self.host_microtasks) {
            job.visit(visit);
        }
        if let Some(job) = self.active_job {
            job.visit(visit);
        }
        for upvalue in &self.open_upvals {
            if let Some(&value) = self.regs.get(upvalue.slot as usize) {
                visit(value);
            }
        }
        let mut rev = self.active_revive.as_deref();
        while let Some(active) = rev {
            active.visit_roots(visit);
            rev = active.prev.as_deref();
        }
        self.intrinsics
            .visit_roots(&mut |id| visit(Value::from_object(id)));
    }

    /// Collects all VM roots for an explicit GC pass.
    pub fn collect_roots(&self) -> Vec<Value> {
        let mut roots = Vec::with_capacity(
            self.regs.len() + self.frames.len() + self.handle_stack.len() + self.globals.len(),
        );
        self.visit_roots(&mut |value| roots.push(value));
        roots
    }

    #[cfg(feature = "gc_zeal")]
    fn root_zeal_slice(&mut self, extra: &[Value]) {
        for &value in extra {
            if value.is_gc_managed() {
                self.root_temp(value);
            }
        }
    }

    /// Opens a `gc_zeal` root frame with `extra` rooted; returns `0` in shipped builds.
    /// Valid only where shipped builds cannot collect (pure allocations with no safe points).
    #[inline(always)]
    pub(crate) fn enter_zeal_roots(&mut self, extra: &[Value]) -> usize {
        #[cfg(feature = "gc_zeal")]
        {
            let base = self.enter_roots();
            self.root_zeal_slice(extra);
            base
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            let _ = extra;
            0
        }
    }

    /// Closes a `gc_zeal` root frame opened by `enter_zeal_roots`; empty in shipped builds.
    /// Keeps `gc_zeal` and shipped builds on one function body without changing shipped codegen.
    #[inline(always)]
    pub(crate) fn exit_zeal_roots(&mut self, base: usize) {
        #[cfg(feature = "gc_zeal")]
        self.exit_roots(base);
        #[cfg(not(feature = "gc_zeal"))]
        let _ = base;
    }

    /// Runs `f` with VM state and `extra` rooted under `gc_zeal`; runs `f(self)` otherwise.
    /// Valid only where shipped builds cannot collect so `?` exits cannot leak root frames.
    #[inline(always)]
    pub(crate) fn with_zeal_roots<R>(
        &mut self,
        extra: &[Value],
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        #[cfg(feature = "gc_zeal")]
        {
            let base = self.enter_zeal_roots(extra);
            let result = f(self);
            self.exit_roots(base);
            result
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            let _ = extra;
            f(self)
        }
    }

    /// Runs one `gc_zeal` collection with VM state and `extra` rooted; empty in shipped builds.
    /// Lets fast allocators that bypass `Heap::alloc_object` still stress GC before allocating.
    #[inline(always)]
    pub(crate) fn zeal_collect_with(&mut self, extra: &[Value]) {
        #[cfg(feature = "gc_zeal")]
        {
            let base = self.enter_zeal_roots(extra);
            crate::gc::collect_before_allocation(&mut self.heap);
            self.exit_roots(base);
        }
        #[cfg(not(feature = "gc_zeal"))]
        let _ = extra;
    }

    /// Collects under `gc_zeal` and keeps VM state and `extra` rooted across `f`; no-op otherwise.
    /// Covers fast allocators whose slow fallback calls `Heap::alloc_object` under stress.
    #[inline(always)]
    pub(crate) fn with_zeal_collect<R>(
        &mut self,
        extra: &[Value],
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        #[cfg(feature = "gc_zeal")]
        {
            let base = self.enter_zeal_roots(extra);
            crate::gc::collect_before_allocation(&mut self.heap);
            let result = f(self);
            self.exit_roots(base);
            result
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            let _ = extra;
            f(self)
        }
    }
}
