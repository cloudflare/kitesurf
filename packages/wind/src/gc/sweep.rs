// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frees what the collection did not reach. After a young collection this only looks at what
//! was handed out since the last one, so its cost does not depend on the size of the heap.

use super::GcStats;
use super::mark::Work;
use crate::heap::{Arena, BufferBytes, FLAG_TRACE, Heap, ObjHeader, ObjectKind, payload_index};
use crate::host::{HostHandle, HostHooks};
use crate::value::ObjectId;

#[inline]
fn sweep_arena<T: BufferBytes>(arena: &mut Arena<T>, full: bool) -> usize {
    if arena.slots_len() == 1 {
        return 0;
    }
    arena.sweep(full, drop)
}

#[inline(never)]
pub(super) fn sweep<V>(heap: &mut Heap, work: &Work, host: &mut dyn HostHooks<V>) -> GcStats {
    let full = work.full;
    let mut stats = GcStats {
        full,
        objects_visited: work.visited,
        ..GcStats::default()
    };
    let mut dispose = |heap: &mut Heap, id: ObjectId, header: &ObjHeader| {
        if cfg!(feature = "gc_zeal") && Heap::is_plain_inline(header) {
            return;
        }
        match header.kind {
            ObjectKind::Promise
                if header.elements.is_none()
                    && header.aux == 0
                    && header.flags & FLAG_TRACE == 0 =>
            {
                heap.promises.free_raw(payload_index(header));
            }
            ObjectKind::Array if header.flags & FLAG_TRACE == 0 => {
                free_array_slots(heap, header);
            }
            _ => dispose_complex(heap, id, header, host),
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
    let external = &mut heap.external;
    stats.strings_freed = heap.strings.sweep(full, |text| external.keep_text(&text));
    stats.symbols_freed = sweep_arena(&mut heap.symbols, full);
    stats.bigints_freed = sweep_arena(&mut heap.bigints, full);
    stats.upvalues_freed = sweep_arena(&mut heap.upvalues, full);
    stats.closures_freed = if heap.closures.slots_len() == 1 {
        0
    } else {
        let spare = &mut heap.spare_lists;
        heap.closures
            .sweep(full, |closure| spare.keep(closure.upvalues))
    };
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

#[inline]
fn free_array_slots(heap: &mut Heap, header: &ObjHeader) {
    if let Some(elements) = header.elements {
        heap.elements.free(elements);
    }
    if let Some(dict) = heap.dict_of(header) {
        heap.dicts.free_raw(dict.raw());
    } else if let Some(buffer) = heap.overflow_of(header) {
        heap.free_overflow(buffer);
    }
}

#[inline(never)]
fn dispose_complex<V>(
    heap: &mut Heap,
    id: ObjectId,
    header: &ObjHeader,
    host: &mut dyn HostHooks<V>,
) {
    match header.kind {
        ObjectKind::ArrayBuffer | ObjectKind::TypedArray => {
            if let Some(handle) = release_external(heap, id, header) {
                host.on_external_object_swept(handle);
            }
            heap.free_slots(id, header);
        }
        ObjectKind::Host => {
            heap.free_slots(id, header);
            heap.external.remove_wrapper();
            host.on_host_object_swept(header.host_handle());
        }
        _ => heap.free_slots(id, header),
    }
}

/// Forgets what the host shares with a dead buffer or view, and returns the handle that the host
/// can let go of. This comes before `free_slots`, because the slot of a view names its buffer.
#[inline(never)]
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

#[cfg(test)]
mod tests {
    use super::super::{RootScope, collect};
    use crate::heap::{
        ElementsKind, FLAG_TRACE, Heap, ObjHeader, ObjectKind, SlabClass, StackTraceData,
    };
    use crate::host::NoopHostHooks;
    use crate::shape::DictObject;
    use crate::value::{ShapeId, Value};

    #[test]
    fn sweep_frees_plain_and_complex_arrays_and_bumps_proto_epochs() {
        let mut heap = Heap::new();
        let (plain_elems, dict_elems, dict_raw, traced_arr, traced_elems, trace_raw) = {
            let mut scope = RootScope::new(&mut heap);
            let plain_arr = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(plain_arr);
            let plain_elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedI32(vec![1, 2, 3]));
            let mut h = scope.heap().header(plain_arr);
            h.elements = Some(plain_elems);
            scope.heap_mut().set_header(plain_arr, &h);

            let dict_arr = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(dict_arr);
            let dict_elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedI32(vec![4]));
            let dict_raw = scope.heap_mut().dicts.alloc_raw(DictObject::new());
            let mut h = scope.heap().header(dict_arr);
            h.elements = Some(dict_elems);
            h.shape = ShapeId::DICT;
            h.aux = dict_raw;
            scope.heap_mut().set_header(dict_arr, &h);

            let traced_arr = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(traced_arr);
            let traced_elems = scope
                .heap_mut()
                .alloc_elements(ElementsKind::PackedI32(vec![5]));
            let trace_raw = scope
                .heap_mut()
                .stack_traces
                .alloc_raw(StackTraceData::Override(Value::from_i32(7)));
            scope
                .heap_mut()
                .stack_trace_objects
                .insert(traced_arr, trace_raw);
            let mut h = scope.heap().header(traced_arr);
            h.elements = Some(traced_elems);
            h.flags |= FLAG_TRACE;
            scope.heap_mut().set_header(traced_arr, &h);

            let empty_arr = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(empty_arr);
            (
                plain_elems,
                dict_elems,
                dict_raw,
                traced_arr,
                traced_elems,
                trace_raw,
            )
        };
        let epoch = heap.shapes.global_proto_epoch();
        let stats = collect(&mut heap, &[], &mut NoopHostHooks);
        assert_eq!(stats.objects_freed, 4);
        assert!(heap.shapes.global_proto_epoch() > epoch);
        assert!(heap.elements.get(plain_elems).is_none());
        assert!(heap.elements.get(dict_elems).is_none());
        assert!(heap.elements.get(traced_elems).is_none());
        assert!(heap.dicts.get_raw(dict_raw).is_none());
        assert!(heap.stack_traces.get_raw(trace_raw).is_none());
        assert!(!heap.stack_trace_objects.contains_key(&traced_arr));
        assert_eq!(heap.miscounted(), []);
    }
}
