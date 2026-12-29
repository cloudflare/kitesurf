// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gives memory back when a full collection finds much more room than values. Otherwise one burst
//! of garbage would keep the heap at its largest size for as long as the page lives.

use crate::collections::HashMap;
use core::hash::{BuildHasher, Hash};
use alloc::vec::Vec;

use super::Heap;

/// Anything smaller stays as it is. The program most likely needs it again, and there are only
/// about thirty such lists.
pub(super) const MIN_TRIM_BYTES: usize = 64 * 1024;

#[optimize(size)]
fn is_mostly_unused(len: usize, capacity: usize, entry_bytes: usize) -> bool {
    capacity * entry_bytes >= MIN_TRIM_BYTES && len * 4 <= capacity
}

#[optimize(size)]
pub(crate) fn trim_list<T>(list: &mut Vec<T>) {
    if is_mostly_unused(list.len(), list.capacity(), size_of::<T>()) {
        list.shrink_to_fit();
    }
}

#[optimize(size)]
#[inline(never)]
pub(crate) fn trim_map<K: Eq + Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>) {
    if is_mostly_unused(map.len(), map.capacity(), size_of::<(K, V)>()) {
        map.shrink_to_fit();
    }
}

macro_rules! for_other_arenas {
    ($heap:ident, |$arena:ident| $body:expr) => {
        for_arenas!(@each $heap, $arena, $body; symbols, bigints, elements.slots,
            dicts, closures, upvalues, array_buffers, typed_arrays, maps, sets,
            weak_maps, weak_sets, weak_refs, finalization_registries, proxies, promises,
            native_slots, generators, arguments, stack_traces)
    };
}

/// Runs `$body` for every arena of the heap. One that is missing here would keep the size it had
/// in the largest burst, and would grow without asking for room below the cell table.
macro_rules! for_arenas {
    ($heap:ident, |$arena:ident| $body:expr) => {
        for_arenas!(@each $heap, $arena, $body; strings.dynamic, symbols, bigints, elements.slots,
            dicts, closures, upvalues, array_buffers, typed_arrays, maps, sets,
            weak_maps, weak_sets, weak_refs, finalization_registries, proxies, promises,
            native_slots, generators, arguments, stack_traces)
    };
    (@each $heap:ident, $arena:ident, $body:expr; $($field:ident $(.$inner:ident)?),*) => {
        $({
            let $arena = &mut $heap.$field$(.$inner)?;
            $body;
        })*
    };
}

pub(super) use for_arenas;

impl Heap {
    /// Only for the end of a full collection, when nobody holds an address. Without `at_once`, room
    /// that was in use since the last one stays, because growing again leaves holes in the memory.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn trim(&mut self, at_once: bool) {
        self.strings.dynamic.trim_preserving_young(at_once);
        for_other_arenas!(self, |arena| arena.trim(at_once));
        self.strings.trim_compound();
        self.elements.trim_has_values();
        self.elements.trim_spares();
        self.trim_pages(at_once);
        self.upval_lists.trim(at_once);
        self.external.trim();
        if let Some(spares) = self.bigint_spares.as_deref_mut() {
            spares.trim();
        }
        self.roots.trim();
        trim_list(&mut self.key_strings);
        trim_map(&mut self.stack_trace_objects);
    }

    /// The memory of all lists that grow with the number of objects, in use or not.
    #[cfg(test)]
    pub(crate) fn capacity_bytes(&mut self) -> usize {
        let mut bytes = self.cells.capacity() * super::GRANULE_BYTES
            + self.marks.capacity_bytes()
            + self.page_class.capacity()
            + self.written.capacity() * size_of::<super::ObjectId>()
            + self.upval_lists.capacity_bytes()
            + self.stack_trace_objects.capacity() * size_of::<(super::ObjectId, u32)>()
            + self.key_strings.capacity() * size_of::<crate::value::StringId>()
            + self.elements.spares_capacity_bytes()
            + self
                .bigint_spares
                .as_deref()
                .map_or(0, super::spare_limbs::SpareLimbs::capacity_bytes);
        for_arenas!(self, |arena| bytes += arena.capacity_bytes());
        bytes
    }
}
