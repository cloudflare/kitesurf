// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The collections that the interpreter starts itself. Embedders that ask for one get a full
//! collection, because they rely on dead host objects and weak references to be noticed.

use alloc::vec::Vec;

use super::Vm;
use super::frame::{
    CLEAR_ON_RETURN, FRAME_IS_ASYNC, FRAME_IS_ENTRY, FRAME_IS_GENERATOR, FRAME_IS_INVOKE,
    FRAME_IS_ROUND, FRAME_IS_SUPER, FRAME_IS_TRAP, MAX_CALL_DEPTH, METHOD_GET_DST,
    PROMISE_EXEC_DST, PendingCompletion,
};
use crate::compiler::bytecode::{Opcode, decode_a, decode_op};
use crate::error::JsError;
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

    /// Returns the termination error when the VM has already stopped fatally.
    #[cold]
    #[inline(never)]
    pub(crate) fn check_limits(&mut self, _host: &mut dyn HostHooks<Vm>) -> Option<JsError> {
        if self.is_terminated() {
            return self.terminated_error();
        }
        None
    }

    /// Makes room for new objects. Usually it is enough to look at the young ones.
    pub(crate) fn collect_due(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        let stats = if vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
            vm.clear_collection_caches();
            GcStats::default()
        } else if !vm.heap.wants_full_collection() {
            vm.collect_young(host)
        } else {
            vm.collect_all(host, false)
        };
        guard.disarm();
        stats
    }

    pub(super) fn clear_collection_caches(&mut self) {
        self.proto_cache.bump_root_additions();
        self.name_lists.clear_root_shape_cache();
    }

    /// Clears every cache guarded by a 32-bit shape epoch, then resets those epochs to `1`.
    /// Runs only when a counter saturates at `u32::MAX`, keeping hot lookups unchanged.
    #[cold]
    #[inline(never)]
    pub(crate) fn clear_saturated_proto_epochs(&mut self) {
        self.proto_cache.clear();
        super::name_lists::clear_cached(self);
        super::instance_of::clear_proto_caches(self);
        self.heap.regexp_lookups.protocol = None;
        for body in self.chunks.verified_mut() {
            body.clear_proto_ics();
        }
        self.heap.shapes.reset_saturated_proto_epochs();
    }

    #[inline(always)]
    pub(crate) fn fresh_global_proto_epoch_u32(&mut self) -> u32 {
        let epoch = self.heap.shapes.global_proto_epoch_u32();
        if epoch == u32::MAX {
            self.clear_saturated_proto_epochs();
            return self.heap.shapes.global_proto_epoch_u32();
        }
        epoch
    }

    #[inline(always)]
    pub(crate) fn fresh_proto_epoch_for(&mut self, object: crate::value::ObjectId) -> u32 {
        let epoch = self.heap.shapes.proto_epoch_for(object);
        if epoch == u32::MAX {
            self.clear_saturated_proto_epochs();
            return self.heap.shapes.proto_epoch_for(object);
        }
        epoch
    }

    #[inline(always)]
    pub(crate) fn fresh_proto_write_epoch(&mut self) -> u32 {
        let epoch = self.heap.shapes.proto_write_epoch();
        if epoch == u32::MAX {
            self.clear_saturated_proto_epochs();
            return self.heap.shapes.proto_write_epoch();
        }
        epoch
    }

    #[inline(always)]
    pub(crate) fn fresh_own_accessor_epoch(&mut self) -> u32 {
        let epoch = self.heap.shapes.own_accessor_epoch();
        if epoch == u32::MAX {
            self.clear_saturated_proto_epochs();
            return self.heap.shapes.own_accessor_epoch();
        }
        epoch
    }

    #[inline(always)]
    pub(crate) fn fresh_gc_object_epoch(&mut self) -> u32 {
        let epoch = self.heap.shapes.gc_object_epoch();
        if epoch == u32::MAX {
            self.clear_saturated_proto_epochs();
            return self.heap.shapes.gc_object_epoch();
        }
        epoch
    }

    pub(crate) fn collect_young(&mut self, host: &mut dyn HostHooks<Vm>) -> GcStats {
        #[cfg(any(test, debug_assertions))]
        crate::host::assert_automatic_gc_host(host);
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
        #[cfg(any(test, debug_assertions))]
        self.assert_post_gc_registers();
        self.adopt_texts();
        self.clear_collection_caches();
        stats
    }

    /// Verifies zero dead handles remain in `vm.regs` and open upvalues stay inside frames.
    /// Runs only after completed sweeps in debug and test builds, with zero release cost.
    #[cfg(any(test, debug_assertions))]
    #[inline(never)]
    pub(super) fn assert_post_gc_registers(&self) {
        if self.heap.unswept.is_some() {
            return;
        }
        for (slot, &value) in self.regs.iter().enumerate() {
            assert!(
                !value.is_gc_managed() || self.heap.exists(value),
                "register slot {slot} holds dead handle {value:?} after collection",
            );
        }
        for upvalue in &self.open_upvals {
            let slot = upvalue.slot;
            let owned = (slot as usize) < self.regs.len()
                && self
                    .frames
                    .iter()
                    .any(|frame| slot >= frame.reg_base() && slot < frame.reg_end());
            assert!(owned, "open upvalue slot {slot} lies outside active frames");
        }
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
            if !cold.occupied {
                continue;
            }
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
        for value in self.module_roots.iter() {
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
