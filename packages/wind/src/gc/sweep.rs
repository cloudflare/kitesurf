// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frees what the collection did not reach. After a young collection this only looks at what
//! was handed out since the last one, so its cost does not depend on the size of the heap.

use super::GcStats;
use super::mark::Work;
use crate::heap::{Heap, ObjHeader, ObjectKind, payload_index};
use crate::host::{HostHandle, HostHooks};
use crate::value::ObjectId;

/// Whether the program may go on before everything is freed. Who asks for a collection, like an
/// embedder that is short of memory, wants to have it done.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Sweep {
    AtOnce,
    InPieces,
}

/// Has to follow `weak::forget_dead` at once. When this returns, nothing can find a dead object any
/// more, even if it has not been freed yet.
pub(super) fn sweep<V>(
    heap: &mut Heap,
    work: &Work,
    host: &mut dyn HostHooks<V>,
    bytes_before: usize,
    how: Sweep,
) -> GcStats {
    let full = work.full;
    let mut stats = GcStats {
        full,
        objects_visited: work.visited,
        ..GcStats::default()
    };
    let mut dispose = |heap: &mut Heap, id: ObjectId, header: &ObjHeader| {
        if let Some(handle) = free_contents(heap, id, header) {
            host.on_external_object_swept(handle);
        }
        if header.kind == ObjectKind::Host {
            host.on_host_object_swept(header.host_handle());
        }
    };
    stats.objects_freed = heap.release_watched(full, &mut dispose);
    if how == Sweep::InPieces && heap.begin_sweep(full, bytes_before) {
        stats.total_freed = stats.objects_freed;
        stats.objects_live = heap.object_count();
        stats.live_bytes = heap.live_bytes();
        return stats;
    }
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
    heap.finish_collection(full, bytes_before);
    stats
}

/// Frees what the dead object `id` owns, except for its cell. Returns a handle when the embedder
/// has the bytes of it and has to be told.
pub(crate) fn free_contents(
    heap: &mut Heap,
    id: ObjectId,
    header: &ObjHeader,
) -> Option<HostHandle> {
    let handle = release_external(heap, id, header);
    heap.free_slots(id, header);
    handle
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

/// The buffer can be dead too, and then its list of views is gone already. Another object can have
/// its cell by now, but no other buffer has this view, so there is nothing to remove.
fn unlink_view(heap: &mut Heap, buffer: ObjectId, view: ObjectId) {
    let (kind, slot) = heap.kind_payload_of(buffer);
    if kind == ObjectKind::ArrayBuffer {
        heap.external.unlink_view(slot, view);
    }
}
