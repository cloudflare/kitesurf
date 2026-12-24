// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use super::Vm;
use super::frame::{FRAME_IS_GENERATOR, MAX_CALL_DEPTH, PendingCompletion};
use crate::gc::GcStats;
use crate::gc::steps;
use crate::host::HostHooks;
use crate::value::Value;

/// Collects roots for a young collection without checking each value at every call site.
struct Roots<'a> {
    values: &'a mut Vec<Value>,
}

impl Roots<'_> {
    fn add(&mut self, value: Value) {
        self.values.push(value);
    }
}

#[cfg(test)]
mod tests;

impl Vm {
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
        if self.heap.live_bytes() >= self.heap.gc_threshold() {
            self.collect_due(host);
        }
    }

    /// Makes room for new objects. Usually it is enough to look at the young ones.
    pub(crate) fn collect_due(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        if self.heap.phases.unswept.is_some() {
            self.heap.sweep_step();
            self.adopt_texts();
            return GcStats::default();
        }
        if let Some(count) = self.heap.next_step() {
            return self.mark_some(host, count);
        }
        if !self.heap.wants_full_collection() {
            return self.collect_young(host);
        }
        if !self.installing_builtins
            && let Some(limit) = self.heap.limit_of_steps()
        {
            host.before_gc(self);
            self.drop_unused_registers();
            let mut roots = Vec::new();
            self.visit_roots(&mut |value| roots.push(value));
            self.chunks.constants_are_marked();
            steps::start(&mut self.heap, &roots, limit);
            return GcStats::default();
        }
        self.collect_all(host, false)
    }

    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        if self.heap.phases.marking.is_some() {
            return self.collect_all(host, false);
        }
        host.before_gc(self);
        self.drop_unused_registers();
        let mut roots = Vec::new();
        let mut sink = Roots { values: &mut roots };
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
        // Test builds follow the old roots too, to check that nothing was freed too early.
        // Otherwise they would only be queued to find out that they are old.
        if !cfg!(test) {
            let heap = &self.heap;
            roots.retain(|value| !heap.is_settled(*value));
        }
        let stats = crate::gc::collect_young(&mut self.heap, &roots, host);
        self.adopt_texts();
        stats
    }

    fn mark_some(&mut self, host: &mut dyn HostHooks<Vm>, count: usize) -> GcStats {
        if !steps::advance(&mut self.heap, count) {
            return GcStats::default();
        }
        host.before_gc(self);
        self.drop_unused_registers();
        let mut roots = Vec::new();
        let mut add = |value| {
            if cfg!(test) || !self.heap.is_settled(value) {
                roots.push(value);
            }
        };
        self.visit_data_roots(&mut add);
        self.chunks.visit_new_constants(&mut add);
        self.chunks.constants_are_marked();
        let stats = steps::finish(&mut self.heap, &roots, host);
        self.adopt_texts();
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
            let start = (frame.reg_base as usize).saturating_sub(gen_slot);
            let end = (frame.reg_end as usize).min(self.regs.len());
            for &value in self.regs.get(start..end).unwrap_or(&[]) {
                visit(value);
            }
            visit(Value::from_object(frame.closure));
        }
        if let Some(parked) = self.parked_gen {
            let start = (parked.frame.reg_base as usize).saturating_sub(1);
            let end = (parked.frame.reg_end as usize).min(self.regs.len());
            for &value in self.regs.get(start..end).unwrap_or(&[]) {
                visit(value);
            }
            visit(Value::from_object(parked.frame.closure));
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
        for binding in &self.globals {
            visit(binding.value);
        }
        for &value in self
            .hidden_globals
            .values()
            .chain(self.type_names.iter().flatten())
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
        for upvalue in &self.open_upvals {
            if let Some(&value) = self.regs.get(upvalue.slot as usize) {
                visit(value);
            }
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
}
