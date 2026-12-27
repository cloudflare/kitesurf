// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Weak collections, weak references and finalization registries. An entry that a young
//! collection does not see is old on both sides, so it cannot have to go.

use super::mark::{Work, drain, waiting_key};
use crate::heap::{Edges, Heap, NO_KEY_STRING, payload_index, trim_map};
use crate::value::{ObjectId, Value};

#[cfg(test)]
thread_local! {
    static EPHEMERON_VISITS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_ephemeron_visits() -> usize {
    EPHEMERON_VISITS.with(|cell| cell.replace(0))
}

/// Marks everything that can be reached, including the values of weak maps whose keys can. Each
/// map is read once, because the values of keys that turn up later wait in `Work::waiting`.
#[optimize(size)]
pub(super) fn mark_all(heap: &mut Heap, work: &mut Work) {
    #[cfg(test)]
    if work.maps_read == 0 {
        take_ephemeron_visits();
    }
    drain(heap, work);
    while let Some(&raw) = work.weak_maps.get(work.maps_read) {
        work.maps_read += 1;
        read_map(heap, work, raw);
        drain(heap, work);
    }
}

#[optimize(size)]
fn read_map(heap: &Heap, work: &mut Work, raw: u32) {
    let Some(data) = heap.weak_maps.get_raw(raw) else {
        return;
    };
    for (&key, &value) in &data.entries {
        #[cfg(test)]
        EPHEMERON_VISITS.with(|cell| cell.set(cell.get() + 1));
        if heap.is_settled(key) {
            work.value(value);
        } else {
            work.waiting
                .get_or_insert_with(Default::default)
                .entry(waiting_key(key))
                .or_default()
                .push(value);
        }
    }
}

/// Removes what died before its ids can be used again.
/// Nothing may be marked after this.
#[optimize(size)]
pub(super) fn forget_dead(heap: &mut Heap, work: &Work) {
    let mut key_strings = core::mem::take(&mut heap.key_strings);
    for slot in &mut key_strings {
        if *slot != NO_KEY_STRING && !heap.is_settled(Value::from_string(*slot)) {
            *slot = NO_KEY_STRING;
        }
    }
    heap.key_strings = key_strings;
    for &raw in &work.weak_maps {
        let Some(mut data) = heap.weak_maps.revise(raw, core::mem::take) else {
            continue;
        };
        data.entries.retain(|&key, _| heap.is_settled(key));
        if !data.last_key.is_empty() && !heap.is_settled(data.last_key) {
            data.last_key = Value::EMPTY;
            data.last_value = Value::EMPTY;
        }
        trim_map(&mut data.entries);
        heap.weak_maps.revise(raw, |slot| *slot = data);
    }
    for &raw in &work.weak_sets {
        let Some(mut data) = heap.weak_sets.revise(raw, core::mem::take) else {
            continue;
        };
        data.entries.retain(|&value| heap.is_settled(value));
        heap.weak_sets.revise(raw, |slot| *slot = data);
    }
    for &raw in &work.weak_refs {
        let target = heap.weak_refs.get_raw(raw).and_then(|data| data.target);
        if target.is_some_and(|target| !heap.is_settled(target)) {
            heap.weak_refs.revise(raw, |data| data.target = None);
        }
    }
    let mut pending = core::mem::take(&mut heap.pending_finalizations);
    pending.retain(|&registry| heap.is_settled(registry));
    heap.pending_finalizations = pending;
    crate::heap::literal_sites::harvest_dead_literal_sites(heap);
    if work.full {
        for &registry in &work.registries {
            expire_targets(heap, registry);
        }
    }
}

#[optimize(size)]
fn expire_targets(heap: &mut Heap, registry: ObjectId) {
    let raw = payload_index(&heap.header(registry));
    let Some(mut data) = heap.finalization_registries.revise(raw, core::mem::take) else {
        return;
    };
    for cell in data.registrations.iter_mut().chain(&mut data.ready) {
        if !heap.is_settled(cell.unregister_token) {
            cell.unregister_token = Value::UNDEFINED;
        }
    }
    let ready = &mut data.ready;
    data.registrations.retain_mut(|cell| {
        if heap.is_settled(cell.target) {
            return true;
        }
        cell.target = Value::UNDEFINED;
        ready.push_back(*cell);
        false
    });
    heap.finalization_registries
        .revise(raw, |slot| *slot = data);
    heap.queue_finalization_cleanup(registry);
}
