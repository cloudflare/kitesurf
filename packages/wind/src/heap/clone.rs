// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold `Heap` clone used when a realm snapshot is copied.

use super::Heap;

static NEXT_HEAP_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

pub(super) fn next_heap_id() -> u64 {
    NEXT_HEAP_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

impl Clone for Heap {
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        Self {
            id: next_heap_id(),
            cells: self.cells.clone(),
            marks: self.marks.clone(),
            written: self.written.clone(),
            became_old: self.became_old,
            page_class: self.page_class.clone(),
            free_heads: self.free_heads,
            bump_next: self.bump_next,
            bump_end: self.bump_end,
            pages: self.pages.clone(),
            allocs_since_gc: self.allocs_since_gc,
            strings: self.strings.clone(),
            key_strings: self.key_strings.clone(),
            shapes: self.shapes.clone(),
            symbols: self.symbols.clone(),
            bigints: self.bigints.clone(),
            elements: self.elements.clone(),
            buffers: self.buffers.clone(),
            dicts: self.dicts.clone(),
            closures: self.closures.clone(),
            upvalues: self.upvalues.clone(),
            spare_lists: self.spare_lists.clone(),
            array_buffers: self.array_buffers.clone(),
            typed_arrays: self.typed_arrays.clone(),
            maps: self.maps.clone(),
            sets: self.sets.clone(),
            weak_maps: self.weak_maps.clone(),
            weak_sets: self.weak_sets.clone(),
            weak_refs: self.weak_refs.clone(),
            finalization_registries: self.finalization_registries.clone(),
            proxies: self.proxies.clone(),
            regexps: self.regexps.clone(),
            regexp_lookups: self.regexp_lookups,
            promises: self.promises.clone(),
            native_slots: self.native_slots.clone(),
            generators: self.generators.clone(),
            arguments: self.arguments.clone(),
            stack_traces: self.stack_traces.clone(),
            stack_trace_objects: self.stack_trace_objects.clone(),
            external: self.external.clone(),
            roots: self.roots.clone(),
            keep_during_job: self.keep_during_job.clone(),
            pending_finalizations: self.pending_finalizations.clone(),
            live_bytes: self.live_bytes,
            last_room_request: self.last_room_request,
            alloc_count: self.alloc_count,
            freed_count: self.freed_count,
            gc_count: self.gc_count,
            gc_threshold: self.gc_threshold,
            pace: self.pace.clone(),
            literal_sites: None,
        }
    }
}
