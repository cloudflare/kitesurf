// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold `Heap` clone used when a realm snapshot is copied.

use alloc::vec::Vec;

use super::Heap;
use super::unswept;

static NEXT_HEAP_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

pub(super) fn next_heap_id() -> u64 {
    NEXT_HEAP_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

impl Heap {
    /// Builds a zero-allocation placeholder heap for the static VM swap slot.
    /// Every table stays empty so swapping never pins memory behind `Heap::cells`.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            id: 0,
            cells: Vec::new(),
            marks: super::bits::BitSet::default(),
            written: Vec::new(),
            became_old: 0,
            page_class: Vec::new(),
            free_heads: [0; super::SLAB_CLASSES],
            bump_next: [0; super::SLAB_CLASSES],
            bump_end: [0; super::SLAB_CLASSES],
            pages: super::pages::Pages::default(),
            allocs_since_gc: [0; super::SLAB_CLASSES],
            strings: crate::string::StringArena::empty_placeholder(),
            key_strings: Vec::new(),
            shapes: crate::shape::ShapeTable::empty_placeholder(),
            symbols: super::Arena::empty_placeholder(),
            bigints: super::Arena::empty_placeholder(),
            bigint_spares: None,
            elements: super::elements::ElementsArena::empty_placeholder(),
            buffers: super::outside::Buffers::default(),
            dicts: super::Arena::empty_placeholder(),
            closures: super::Arena::empty_placeholder(),
            upvalues: super::Arena::empty_placeholder(),
            upval_lists: super::upval_slab::UpvalSlab::default(),
            array_buffers: super::buffer_arena::BufferArena::empty_placeholder(),
            typed_arrays: super::Arena::empty_placeholder(),
            maps: super::Arena::empty_placeholder(),
            sets: super::Arena::empty_placeholder(),
            weak_maps: super::Arena::empty_placeholder(),
            weak_sets: super::Arena::empty_placeholder(),
            weak_refs: super::Arena::empty_placeholder(),
            finalization_registries: super::Arena::empty_placeholder(),
            proxies: super::Arena::empty_placeholder(),
            regexp_lookups: super::RegExpLookups::default(),
            promises: super::Arena::empty_placeholder(),
            native_slots: super::Arena::empty_placeholder(),
            generators: super::Arena::empty_placeholder(),
            arguments: super::Arena::empty_placeholder(),
            stack_traces: super::Arena::empty_placeholder(),
            stack_trace_objects: crate::collections::FxHashMap::default(),
            external: super::external::ExternalBinary::default(),
            roots: crate::gc::RootStack::new(),
            keep_during_job: Vec::new(),
            pending_finalizations: Vec::new(),
            live_bytes: 0,
            last_room_request: (0, 0),
            cell_table_ptr: 0,
            alloc_count: 0,
            freed_count: 0,
            gc_count: 0,
            gc_threshold: super::MIN_GC_THRESHOLD,
            pace: super::pace::Pace::default(),
            literal_sites: None,
            literal_settled: None,
            literal_settled_epoch: 0,
            unswept: None,
        }
    }
}

impl Clone for Heap {
    #[cold]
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
            bigint_spares: None,
            elements: self.elements.clone(),
            buffers: self.buffers.clone(),
            dicts: self.dicts.clone(),
            closures: self.closures.clone(),
            upvalues: self.upvalues.clone(),
            upval_lists: self.upval_lists.clone(),
            array_buffers: self.array_buffers.clone(),
            typed_arrays: self.typed_arrays.clone(),
            maps: self.maps.clone(),
            sets: self.sets.clone(),
            weak_maps: self.weak_maps.clone(),
            weak_sets: self.weak_sets.clone(),
            weak_refs: self.weak_refs.clone(),
            finalization_registries: self.finalization_registries.clone(),
            proxies: self.proxies.clone(),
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
            last_room_request: (0, 0),
            cell_table_ptr: 0,
            alloc_count: self.alloc_count,
            freed_count: self.freed_count,
            gc_count: self.gc_count,
            gc_threshold: self.gc_threshold,
            pace: self.pace.clone(),
            literal_sites: None,
            literal_settled: None,
            literal_settled_epoch: 0,
            unswept: self.unswept.as_deref().map(unswept::Unswept::clone_box),
        }
    }
}
