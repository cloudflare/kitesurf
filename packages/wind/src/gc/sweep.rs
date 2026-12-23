// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frees what the collection did not reach. After a young collection this only looks at what
//! was handed out since the last one, so its cost does not depend on the size of the heap.

use super::GcStats;
use super::mark::Work;
use super::steps;
use crate::heap::{Heap, ObjHeader, ObjectKind, payload_index};
use crate::host::{HostHandle, HostHooks};
use crate::value::ObjectId;

pub(super) fn sweep<V>(heap: &mut Heap, work: &Work, host: &mut dyn HostHooks<V>) -> GcStats {
    let full = work.full;
    let mut stats = GcStats {
        full,
        objects_visited: work.visited,
        ..GcStats::default()
    };
    let mut dispose = |heap: &mut Heap, id: ObjectId, header: &ObjHeader| {
        if let Some(handle) = release_external(heap, id, header) {
            host.on_external_object_swept(handle);
        }
        heap.free_slots(id, header);
        if header.kind == ObjectKind::Host {
            heap.external.remove_wrapper();
            host.on_host_object_swept(header.host_handle());
        }
    };
    for page in heap.pages_to_sweep(full).into_iter().rev() {
        let swept = heap.sweep_page(page, &mut dispose);
        stats.cells_swept += swept.cells;
        stats.objects_freed += swept.freed;
    }
    if stats.objects_freed > 0 {
        heap.shapes.bump_all_proto_epochs();
    }
    stats.strings_freed = heap.strings.sweep(full);
    stats.symbols_freed = heap.symbols.sweep(full, drop);
    stats.bigints_freed = heap.bigints.sweep(full, drop);
    stats.upvalues_freed = heap.upvalues.sweep(full, drop);
    let spare = &mut heap.spare_lists;
    stats.closures_freed = heap
        .closures
        .sweep(full, |closure| spare.keep(closure.upvalues));
    stats.total_freed = stats.objects_freed
        + stats.strings_freed
        + stats.symbols_freed
        + stats.bigints_freed
        + stats.upvalues_freed
        + stats.closures_freed;
    stats.objects_live = heap.object_count();
    stats.live_bytes = heap.live_bytes();
    stats
}

#[rustfmt::skip]
#[cold]
#[inline(never)]
pub(super) fn begin_lazy_sweep<V>(
    heap: &mut Heap, work: &Work, host: &mut dyn HostHooks<V>, bytes_before: usize,
    young_died: bool, chunks_freed: usize,
) -> Option<GcStats> {
    if cfg!(feature = "gc_zeal") || heap.object_count() < steps::MIN_OBJECTS
        || bytes_before < 16 * 1024 * 1024 { return None; }
    let mut dispose = |heap: &mut Heap, id: ObjectId, header: &ObjHeader| {
        if let Some(handle) = release_external_lazy(heap, id, header) {
            host.on_external_object_swept(handle);
        }
        heap.free_slots_lazy(id, header);
        if header.kind == ObjectKind::Host {
            heap.external.remove_wrapper(); host.on_host_object_swept(header.host_handle());
        }
    };
    let released = heap.try_begin_sweep(bytes_before, young_died, &mut dispose)?;
    Some(GcStats { full: true, objects_visited: work.visited, objects_freed: released,
        chunks_freed, total_freed: released, objects_live: heap.object_count(),
        live_bytes: heap.live_bytes(), ..GcStats::default() })
}

/// Forgets what the host shares with a dead buffer or view, and returns the handle that the host
/// can let go of. This comes before `free_slots`, because the slot of a view names its buffer.
fn release_external(heap: &mut Heap, id: ObjectId, header: &ObjHeader) -> Option<HostHandle> {
    let slot = payload_index(header);
    if header.kind == ObjectKind::ArrayBuffer {
        return heap.external.remove_buffer(slot).map(|entry| entry.handle);
    }
    if header.kind != ObjectKind::TypedArray {
        return None;
    }
    let buffer = heap.typed_arrays.get_raw(slot).and_then(|view| view.buffer);
    if let Some(buffer) = buffer {
        unlink_view(heap, buffer, id);
    }
    let entry = heap.external.remove_view(slot)?;
    if buffer != Some(entry.buffer) {
        unlink_view(heap, entry.buffer, entry.object);
    }
    Some(entry.handle)
}

/// The buffer can be dead too. If it was swept first, its list of views is gone already.
/// Nothing has taken its place yet, so its cell is still free.
fn unlink_view(heap: &mut Heap, buffer: ObjectId, view: ObjectId) {
    let (kind, slot) = heap.kind_payload_of(buffer);
    if kind == ObjectKind::ArrayBuffer {
        heap.external.unlink_view(slot, view);
    }
}

#[rustfmt::skip]
fn release_external_lazy(heap: &mut Heap, id: ObjectId, header: &ObjHeader) -> Option<HostHandle> {
    let slot = payload_index(header);
    match header.kind {
        ObjectKind::ArrayBuffer => return heap.external.remove_buffer(slot).map(|e| e.handle),
        ObjectKind::TypedArray => {}
        _ => return None,
    }
    let unlink = |heap: &mut Heap, buffer: ObjectId, view: ObjectId| {
        let (kind, slot) = heap.kind_payload_of(buffer);
        if kind == ObjectKind::ArrayBuffer { heap.external.unlink_view(slot, view); }
    };
    let buffer = heap.typed_arrays.get_raw(slot).and_then(|view| view.buffer);
    if let Some(buffer) = buffer { unlink(heap, buffer, id); }
    let entry = heap.external.remove_view(slot)?;
    if buffer != Some(entry.buffer) { unlink(heap, entry.buffer, entry.object); }
    Some(entry.handle)
}
