// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use super::Vm;
use super::frame::{FRAME_IS_GENERATOR, MAX_CALL_DEPTH, PendingCompletion};
use crate::gc::GcStats;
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
        if self.heap.gc_due() {
            self.collect_due(host);
        } else if self.heap.should_collect_for_cells(self.heap.live_bytes()) {
            let _ = self.collect_all(host, false);
        }
        self.heap.ensure_arena_room();
    }

    /// Collects at a loop back-edge and reports whether host hooks reallocated `self.regs`.
    /// Runs a full collection directly when triggered ahead of imminent cell-table growth.
    pub(super) fn collect_back_edge(&mut self, host: &mut dyn HostHooks<Vm>, due: bool) -> bool {
        let before = self.regs.as_ptr();
        if due {
            let _ = self.collect_due(host);
        } else {
            let _ = self.collect_all(host, false);
        }
        self.regs.as_ptr() != before
    }

    /// Makes room for new objects. Usually it is enough to look at the young ones.
    pub(crate) fn collect_due(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        if self.heap.unswept.is_some() {
            self.heap.sweep_step();
            return GcStats::default();
        }
        if !self.heap.wants_full_collection() {
            return self.collect_young(host);
        }
        self.collect_all(host, false)
    }

    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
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
