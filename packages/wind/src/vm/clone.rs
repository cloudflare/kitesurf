// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold `Vm` clone used when a realm snapshot is copied.

use alloc::vec::Vec;

use super::Vm;

impl Clone for Vm {
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        assert!(self.frames.is_empty(), "cannot clone Vm with active frames");
        assert!(
            !self.is_terminated(),
            "cannot clone a terminated or poisoned Vm"
        );
        assert!(
            self.parked_gen.is_none(),
            "cannot clone Vm with a parked generator"
        );
        Self {
            call_cache: self.call_cache.clone(),
            heap: self.heap.clone(),
            atoms: self.atoms.clone(),
            pinned_atoms_end: self.pinned_atoms_end,
            atoms_watermark: self.atoms_watermark,
            chunks: self.chunks.clone(),
            code_store: self.code_store.clone(),
            lazy_store: self.lazy_store.clone(),
            lazy_policy: self.lazy_policy,
            lazy_enabled: self.lazy_enabled,
            lazy_compiled: self.lazy_compiled,
            lazy_compiled_bytes: self.lazy_compiled_bytes,
            bigint_scratch: self.bigint_scratch.clone(),
            scratch: super::ScratchPool::default(),
            active_sort: None,
            active_replace: None,
            active_joins: smallvec::SmallVec::new(),
            intrinsics: self.intrinsics,
            atom_prototype: self.atom_prototype,
            atom_constructor: self.atom_constructor,
            atom_then: self.atom_then,
            intact_promise_protocol: self.intact_promise_protocol,
            array_iteration: self.array_iteration,
            regs: self.regs.clone(),
            regs_limit: self.regs_limit,
            saved_reg_pool: Vec::new(),
            async_record_pool: Vec::new(),
            async_chunk_cache: [super::call::AsyncChunkEntry::EMPTY; 16],
            parked_gen: super::iter::ParkedSlot::empty(),
            frames: Vec::new(),
            cold_frames: Vec::new(),
            cold_frames_free: Vec::new(),
            handle_stack: self.handle_stack.clone(),
            kept_targets: self.kept_targets.clone(),
            job_epoch: self.job_epoch,
            global_object: self.global_object,
            symbol_registry: self.symbol_registry,
            globals: self.globals.clone(),
            global_index: self.global_index.clone(),
            hidden_globals: self.hidden_globals.clone(),
            module_slot_bits: self.module_slot_bits.clone(),
            module_atoms: self.module_atoms.clone(),
            source_tables: self.source_tables.clone(),
            installing_builtins: self.installing_builtins,
            live_globals: self.live_globals.clone(),
            global_cache: self.global_cache.clone(),
            open_upvals: self.open_upvals.clone(),
            open_upvals_top: self.open_upvals_top,
            open_for_slot: self.open_for_slot.clone(),
            natives: self.natives.clone(),
            native_objects: self.native_objects.clone(),
            host_roots: self.host_roots.clone(),
            #[cfg(feature = "intl")]
            shared_natives: self.shared_natives.clone(),
            microtasks: self.microtasks.clone(),
            host_microtasks: self.host_microtasks.clone(),
            active_job: self.active_job,
            skip_host_microtask: false,
            await_suspend: 0,
            await_fast_depth: 0,
            await_fast_steps: 0,
            pending_error: self.pending_error.clone(),
            pending_throw: self.pending_throw,
            pending_rejection: self.pending_rejection,
            pending_thrown_value: self.pending_thrown_value,
            pending_thrown_error: self.pending_thrown_error.clone(),
            terminated: None,
            termination_error: None,
            fuel: self.fuel,
            work_remainder: self.work_remainder,
            regex_work_remainder: self.regex_work_remainder,
            tier_up: self.tier_up,
            native_depth: self.native_depth,
            stack_base: self.stack_base,
            stack_weight: self.stack_weight,
            tier_up_yields: self.tier_up_yields,
            proto_cache: self.proto_cache.clone(),
            name_lists: self.name_lists.clone(),
            constructor_shapes: self.constructor_shapes.clone(),
            type_names: self.type_names,
            to_string_tags: self.to_string_tags,
            date_cache: crate::builtins::date::cache::DatePartsCache::empty(),
            private_names: self.private_names.clone(),
            proposals: self.proposals,
            can_block: self.can_block,
            has_dynamic_binding: self.has_dynamic_binding,
            suspended_exec_depth: 0,
        }
    }
}
