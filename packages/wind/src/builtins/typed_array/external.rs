// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host-backed ArrayBuffer, TypedArray, and DataView integration.

use alloc::borrow::Cow;
use alloc::vec::Vec;

use crate::builtins::typed_array_ops::{OOB, TypedArrayKind as Kind, read_le, type_error, write_le};
use crate::builtins::R;
use crate::heap::external::{ExternalBuffer, ExternalView};
use crate::heap::{ArrayBufferData, ObjectKind, PAGE_GRANULES, SlabClass, TypedArrayData};
use crate::host::{BufferViewSpec, HostHandle, HostHooks};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::view::{
    VIEW_KIND, VIEW_OOB, VIEW_TRACKING, alloc_buffer_header, alloc_view_flags, buffer_is_immutable,
    buffer_meta, buffer_ref, buffer_state, resolve_ta,
};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

/// Cached metadata for an ArrayBuffer, including an optional host handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferInfo {
    pub len: u32,
    pub max: u32,
    pub resizable: bool,
    pub shared: bool,
    pub growable: bool,
    pub detached: bool,
    pub external: Option<HostHandle>,
}

/// Resolved buffer, kind, offset, length, and tracking flag of a Wind view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewParts {
    pub buffer: ObjectId,
    pub kind: u8,
    pub byte_offset: u32,
    pub length: u32,
    pub tracking: bool,
}

fn buffer_payload(vm: &Vm, id: ObjectId) -> Option<u32> {
    (vm.heap.kind_of(id) == ObjectKind::ArrayBuffer).then(|| vm.heap.header(id).payload as u32)
}

fn view_slot(vm: &Vm, id: ObjectId) -> Option<(u32, TypedArrayData)> {
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return None;
    }
    let payload = vm.heap.header(id).payload as u32;
    vm.heap
        .typed_arrays
        .get_raw(payload)
        .copied()
        .map(|view| (payload, view))
}

/// Returns the host handle of an external ArrayBuffer, if it has one.
pub fn external_buffer_handle(vm: &Vm, id: ObjectId) -> Option<HostHandle> {
    if !vm.heap.external.has_host_objects() {
        return None;
    }
    let payload = buffer_payload(vm, id)?;
    vm.heap.external.buffer(payload).map(|ext| ext.handle)
}

/// Returns the live byte length of a buffer without borrowing its bytes.
pub fn buffer_byte_len(vm: &Vm, id: ObjectId) -> usize {
    let Some(payload) = buffer_payload(vm, id) else {
        return 0;
    };
    if vm.heap.external.has_host_objects()
        && let Some(ext) = vm.heap.external.buffer(payload)
    {
        return ext.len as usize;
    }
    vm.heap
        .array_buffers
        .get_raw(payload)
        .map_or(0, ArrayBufferData::len)
}

/// Returns the V8 handle of an external TypedArray or DataView view.
pub fn external_view_handle(vm: &Vm, id: ObjectId) -> Option<HostHandle> {
    let (payload, _) = view_slot(vm, id)?;
    vm.heap.external.view(payload).map(|view| view.handle)
}

/// Returns true when a view is backed by a host-managed ArrayBuffer.
/// Inline caches use this to keep external views on the host-synced path.
pub(crate) fn is_external_view(vm: &Vm, id: ObjectId) -> bool {
    if !vm.heap.external.has_host_objects() {
        return false;
    }
    let Some((_, view)) = view_slot(vm, id) else {
        return false;
    };
    view.buffer
        .is_some_and(|buffer| external_buffer_handle(vm, buffer).is_some())
}

/// Returns the synced element length of a TypedArray, or 0 if detached or out of bounds.
/// Callers with host access must call `sync_view_buffer` first for external buffers.
pub(crate) fn live_typed_length(vm: &Vm, id: ObjectId) -> u32 {
    let Some((_, view)) = view_slot(vm, id) else {
        return 0;
    };
    if vm.heap.header(id).flags & VIEW_OOB != 0 {
        return 0;
    }
    let detached = view
        .buffer
        .is_some_and(|buf| buffer_ref(vm, buf).is_ok_and(ArrayBufferData::is_detached));
    if detached { 0 } else { view.length }
}

/// Refreshes a buffer's cached length and detach state from V8.
pub fn sync_external_buffer(vm: &mut Vm, host: HostRef<'_>, id: ObjectId) {
    let Some(handle) = external_buffer_handle(vm, id) else {
        return;
    };
    let Some((len, detached)) = host.host_buffer_len(vm, handle) else {
        return;
    };
    let payload = vm.heap.header(id).payload as u32;
    let mut changed = vm.heap.external.set_len(payload, len);
    if let Some(mut data) = vm.heap.array_buffers.get_raw_mut(payload) {
        if detached {
            if !data.is_detached() {
                data.detach();
                changed = true;
            }
        } else if data.is_detached() {
            *data = ArrayBufferData::host(len);
            changed = true;
        } else if data.set_host_len(len) {
            changed = true;
        }
    }
    if changed {
        sync_buffer_views(vm, id);
        sync_external_views(vm, host, id);
    }
}

/// Syncs the buffer of a TypedArray receiver through the host when it is external.
pub(crate) fn sync_view_buffer(vm: &mut Vm, host: HostRef<'_>, view: ObjectId) {
    let Some((_, data)) = view_slot(vm, view) else {
        return;
    };
    if let Some(buffer) = data.buffer {
        sync_external_buffer(vm, host, buffer);
    }
}

/// Updates `view.length` and bounds flags for every Wind-owned view of `buf`.
pub(super) fn sync_buffer_views(vm: &mut Vm, buf: ObjectId) {
    let Ok((buffer_len, detached)) = buffer_state(vm, buf) else {
        return;
    };
    let buffer_len = buffer_len as u32;
    let targets = buffer_view_targets(vm, buf);
    for (id, payload, declared, tracking, view) in targets {
        if view.kind == VIEW_KIND {
            let mut header = vm.heap.header(id);
            if header.payload >> 32 != 0 {
                header.payload &= 0xFFFF_FFFF;
                vm.heap.set_header(id, &header);
            }
            continue;
        }
        let Some(kind) = Kind::from_code(view.kind) else {
            continue;
        };
        let size = kind.elem_size();
        let (oob, length) = if detached {
            (true, 0)
        } else if tracking {
            let fits = view.byte_offset <= buffer_len;
            (
                !fits,
                if fits {
                    (buffer_len - view.byte_offset) / size
                } else {
                    0
                },
            )
        } else {
            let fits = u64::from(view.byte_offset) + u64::from(declared) * u64::from(size)
                <= u64::from(buffer_len);
            (!fits, if fits { declared } else { 0 })
        };
        set_view_length(vm, id, payload, length, oob);
    }
}

/// Writes a view's length and out-of-bounds flag back to the heap.
fn set_view_length(vm: &mut Vm, id: ObjectId, payload: u32, length: u32, oob: bool) {
    if let Some(mut slot) = vm.heap.typed_arrays.get_raw_mut(payload) {
        slot.length = length;
    }
    let mut header = vm.heap.header(id);
    if oob {
        header.flags |= VIEW_OOB;
        header.payload &= 0xFFFF_FFFF;
    } else {
        header.flags &= !VIEW_OOB;
    }
    vm.heap.set_header(id, &header);
}

/// Refreshes the lengths of V8-owned external views of `buf` from their V8 values.
fn sync_external_views(vm: &mut Vm, host: HostRef<'_>, buf: ObjectId) {
    let Some(buffer_payload) = buffer_payload(vm, buf) else {
        return;
    };
    let Some(views) = vm
        .heap
        .external
        .buffer(buffer_payload)
        .map(|ext| ext.views.clone())
    else {
        return;
    };
    let mut targets = Vec::new();
    for id in views {
        let Some((payload, view)) = view_slot(vm, id) else {
            continue;
        };
        if view.buffer != Some(buf) {
            continue;
        }
        let Some(entry) = vm.heap.external.view(payload).copied() else {
            continue;
        };
        targets.push((id, payload, entry.handle, view.kind == VIEW_KIND));
    }
    for (id, payload, handle, is_dv) in targets {
        let (length, oob) = match host.host_view_len(vm, handle, is_dv) {
            Some((len, v8_offset)) => {
                let current_offset = vm
                    .heap
                    .typed_arrays
                    .get_raw(payload)
                    .map_or(0, |view| view.byte_offset);
                let oob = !is_dv && len == 0 && v8_offset == 0 && current_offset > 0;
                (len, oob)
            }
            None => (0, true),
        };
        set_view_length(vm, id, payload, length, oob);
    }
}

/// Allocates an external ArrayBuffer backed by a host buffer.
#[allow(clippy::too_many_arguments)]
pub fn alloc_external_buffer(
    vm: &mut Vm,
    handle: HostHandle,
    len: u32,
    max: u32,
    resizable: bool,
    shared: bool,
    growable: bool,
    proto: Option<ObjectId>,
) -> ObjectId {
    let raw = vm.heap.array_buffers.alloc_raw(ArrayBufferData::host(len));
    vm.heap.external.insert_buffer(
        raw,
        ExternalBuffer {
            handle,
            len,
            views: Default::default(),
        },
    );
    vm.heap.ask_for_look();
    alloc_buffer_header(vm, raw, max, resizable, shared, growable, proto)
}

/// Allocates an external TypedArray view over `buffer`.
#[allow(clippy::too_many_arguments)]
pub fn alloc_external_typed_array(
    vm: &mut Vm,
    buffer: ObjectId,
    kind: u8,
    byte_offset: u32,
    length: u32,
    proto: Option<ObjectId>,
    handle: HostHandle,
    tracking: bool,
) -> ObjectId {
    let flags = if tracking { VIEW_TRACKING } else { 0 };
    let view = alloc_view_flags(vm, buffer, byte_offset, length, kind, proto, flags);
    record_external_view(vm, view, handle);
    view
}

/// Allocates an external DataView over `buffer`.
#[inline(never)]
pub fn alloc_external_data_view(
    vm: &mut Vm,
    buffer: ObjectId,
    byte_offset: u32,
    length: u32,
    proto: Option<ObjectId>,
    handle: HostHandle,
) -> ObjectId {
    alloc_external_typed_array(
        vm,
        buffer,
        VIEW_KIND,
        byte_offset,
        length,
        proto,
        handle,
        false,
    )
}

/// Returns the kind, byte offset, length, and backing buffer of a Wind view.
pub fn view_parts(vm: &Vm, id: ObjectId) -> Option<ViewParts> {
    let (_, view) = view_slot(vm, id)?;
    Some(ViewParts {
        buffer: view.buffer?,
        kind: view.kind,
        byte_offset: view.byte_offset,
        length: view.length,
        tracking: view_tracking(vm, id),
    })
}

/// Returns a full copy of an internal ArrayBuffer, zero-filling uncommitted lazy tail.
/// Committed bytes are copied directly and the rest stays zero without extra work.
pub fn buffer_bytes(vm: &Vm, id: ObjectId) -> Option<Vec<u8>> {
    let data = buffer_ref(vm, id).ok()?;
    let committed = data.committed()?;
    let mut out = crate::heap::try_alloc_zeroed_bytes(data.len())?;
    out[..committed.len()].copy_from_slice(committed);
    Some(out)
}

/// Returns the committed prefix of an internal ArrayBuffer without copying.
/// Host exports copy only this prefix into an already zeroed V8 buffer.
pub fn buffer_committed_bytes(vm: &Vm, id: ObjectId) -> Option<&[u8]> {
    buffer_ref(vm, id).ok()?.committed()
}

/// Borrows `range` when committed, or copies only `range` with zero-filled tail when reserved.
/// Returns `None` for non-buffers, detached/host buffers, invalid ranges, or allocation failure.
pub fn buffer_slice(
    vm: &Vm,
    id: ObjectId,
    range: core::ops::Range<usize>,
) -> Option<Cow<'_, [u8]>> {
    let data = buffer_ref(vm, id).ok()?;
    let committed = data.committed()?;
    if range.start > range.end || range.end > data.len() {
        return None;
    }
    if range.start == range.end {
        return Some(Cow::Borrowed(&[]));
    }
    if range.end <= committed.len() {
        return Some(Cow::Borrowed(&committed[range]));
    }
    let mut out = crate::heap::try_alloc_zeroed_bytes(range.end - range.start)?;
    if range.start < committed.len() {
        let take = committed.len() - range.start;
        out[..take].copy_from_slice(&committed[range.start..]);
    }
    Some(Cow::Owned(out))
}

/// Writes `src` into a TypedArray, DataView, or local ArrayBuffer at `byte_offset`.
/// Commits reserved storage as needed; writes nothing when it returns `false`.
#[must_use]
pub fn write_view_bytes(vm: &mut Vm, val: Value, byte_offset: usize, src: &[u8]) -> bool {
    let Some(id) = val.as_object() else {
        return false;
    };
    match vm.heap.kind_of(id) {
        ObjectKind::ArrayBuffer => write_buffer_byte_slice(vm, id, byte_offset, src),
        ObjectKind::TypedArray => write_view_byte_slice(vm, id, byte_offset, src),
        _ => false,
    }
}

fn write_buffer_byte_slice(vm: &mut Vm, id: ObjectId, byte_offset: usize, src: &[u8]) -> bool {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer || buffer_is_immutable(vm, id) {
        return false;
    }
    let slot = vm.heap.header(id).payload as u32;
    vm.heap.write_array_buffer_bytes(slot, byte_offset, src) == Some(true)
}

fn write_view_byte_slice(vm: &mut Vm, id: ObjectId, byte_offset: usize, src: &[u8]) -> bool {
    let header = vm.heap.header(id);
    if header.flags & (VIEW_OOB | VIEW_TRACKING) != 0 {
        return false;
    }
    let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32).copied() else {
        return false;
    };
    let Some(buf) = view.buffer else {
        return false;
    };
    let Some(elem_size) = view_elem_size(view.kind) else {
        return false;
    };
    let Some(view_len) = (view.length as usize).checked_mul(elem_size) else {
        return false;
    };
    let Some(end) = byte_offset.checked_add(src.len()) else {
        return false;
    };
    if end > view_len {
        return false;
    }
    let Some(view_end) = (view.byte_offset as usize).checked_add(view_len) else {
        return false;
    };
    let Ok(buf_data) = buffer_ref(vm, buf) else {
        return false;
    };
    if !buf_data.is_local() || view_end > buf_data.len() {
        return false;
    }
    let Some(start) = (view.byte_offset as usize).checked_add(byte_offset) else {
        return false;
    };
    write_buffer_byte_slice(vm, buf, start, src)
}

fn view_elem_size(kind: u8) -> Option<usize> {
    if kind == VIEW_KIND {
        return Some(1);
    }
    Kind::from_code(kind).map(|value| value.elem_size() as usize)
}

/// Returns whether an external view tracks buffer length changes.
pub fn view_tracking(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.kind_of(id) == ObjectKind::TypedArray && vm.heap.header(id).flags & VIEW_TRACKING != 0
}

/// Returns the cached length, max, flags, and host handle of an ArrayBuffer.
pub fn buffer_info(vm: &Vm, id: ObjectId) -> Option<BufferInfo> {
    let data = buffer_ref(vm, id).ok()?;
    let (resizable, shared, growable, max) = buffer_meta(vm, id);
    Some(BufferInfo {
        len: buffer_byte_len(vm, id) as u32,
        max,
        resizable,
        shared,
        growable,
        detached: data.is_detached(),
        external: external_buffer_handle(vm, id),
    })
}

/// Turns an internal buffer into an external one, releasing its Wind bytes.
#[inline(never)]
pub fn externalize_buffer(vm: &mut Vm, id: ObjectId, handle: HostHandle, len: u32) {
    let Some(payload) = buffer_payload(vm, id) else {
        return;
    };
    if let Some(mut data) = vm.heap.array_buffers.get_raw_mut(payload) {
        *data = ArrayBufferData::host(len);
    }
    let views = match vm.heap.external.buffer(payload) {
        Some(ext) => ext.views.clone(),
        None => collect_heap_views(vm, id).into_iter().collect(),
    };
    for &view_id in &views {
        let mut header = vm.heap.header(view_id);
        header.payload &= 0xFFFF_FFFF;
        vm.heap.set_header(view_id, &header);
    }
    vm.heap
        .external
        .insert_buffer(payload, ExternalBuffer { handle, len, views });
}

/// Stores the V8 wrapper handle of a Wind view.
#[inline(never)]
pub fn record_external_view(vm: &mut Vm, view: ObjectId, handle: HostHandle) {
    let Some((payload, data)) = view_slot(vm, view) else {
        return;
    };
    let mut header = vm.heap.header(view);
    header.payload &= 0xFFFF_FFFF;
    vm.heap.set_header(view, &header);
    let Some(buffer) = data.buffer else {
        return;
    };
    vm.heap.external.insert_view(
        payload,
        ExternalView {
            handle,
            object: view,
            buffer,
        },
    );
    register_buffer_view(vm, buffer, view);
}

/// Returns the original prototype for a typed array kind, independent of globals.
pub fn typed_array_proto_for_kind(vm: &mut Vm, _host: HostRef<'_>, kind: Kind) -> Option<ObjectId> {
    vm.intrinsics.typed_array_protos[usize::from(kind.code())]
}

/// Returns the original SharedArrayBuffer prototype, independent of globals.
pub fn shared_array_buffer_proto(vm: &mut Vm, _host: HostRef<'_>) -> Option<ObjectId> {
    vm.intrinsics.shared_array_buffer_proto
}

/// Routes a TypedArray method on an external buffer to the host.
pub(super) fn external_typed_call(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    method: &str,
    args: &[Value],
) -> Option<R<Value>> {
    let id = this.as_object()?;
    let parts = resolve_ta(vm, this).ok()?;
    let handle = external_buffer_handle(vm, parts.buf)?;
    sync_external_buffer(vm, host, parts.buf);
    // The host does not know a subclass, whose constructor has to create the result.
    let creates_result = matches!(method, "subarray" | "slice" | "map" | "filter");
    if creates_result && parts.proto != typed_array_proto_for_kind(vm, host, parts.kind) {
        return None;
    }
    let parts = resolve_ta(vm, this).unwrap_or(parts);
    let spec = BufferViewSpec {
        kind: parts.view.kind,
        byte_offset: parts.view.byte_offset,
        length: parts.view.length,
        wind_id: id.raw(),
        tracking: parts.tracking,
    };
    host.host_buffer_op(vm, handle, Some(spec), method, args)
}

/// Routes an ArrayBuffer method on an external buffer to the host.
pub(super) fn external_buffer_call(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    method: &str,
    args: &[Value],
) -> Option<R<Value>> {
    let id = this.as_object()?;
    let handle = external_buffer_handle(vm, id)?;
    let result = host.host_buffer_op(vm, handle, None, method, args);
    if result.is_some() {
        sync_external_buffer(vm, host, id);
    }
    result
}

/// Returns whether `kind` is an integer TypedArray kind used by Atomics.
pub(crate) fn atomic_integer_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Int8
            | Kind::Uint8
            | Kind::Int16
            | Kind::Uint16
            | Kind::Int32
            | Kind::Uint32
            | Kind::BigInt64
            | Kind::BigUint64
    )
}

/// Reads a little-endian Atomics value from an external buffer.
pub(crate) fn external_atomic_read(
    vm: &mut Vm,
    host: HostRef<'_>,
    buffer: ObjectId,
    start: usize,
    size: usize,
) -> Option<R<u64>> {
    let handle = external_buffer_handle(vm, buffer)?;
    let mut bytes = [0u8; 8];
    if !host.host_buffer_read(vm, handle, start as u32, &mut bytes[..size]) {
        return Some(Err(type_error(OOB)));
    }
    Some(Ok(read_le(&bytes[..size])))
}

/// Writes a little-endian Atomics value to an external buffer.
pub(crate) fn external_atomic_write(
    vm: &mut Vm,
    host: HostRef<'_>,
    buffer: ObjectId,
    start: usize,
    size: usize,
    raw: u64,
) -> Option<R<()>> {
    let handle = external_buffer_handle(vm, buffer)?;
    let mut bytes = [0u8; 8];
    write_le(&mut bytes[..size], raw);
    if !host.host_buffer_write(vm, handle, start as u32, &bytes[..size]) {
        return Some(Err(type_error(OOB)));
    }
    Some(Ok(()))
}

/// Adds a view id to its external buffer's view list when the buffer is external.
pub(super) fn register_buffer_view(vm: &mut Vm, buffer: ObjectId, view: ObjectId) {
    if !vm.heap.external.has_host_objects() {
        return;
    }
    let Some(payload) = buffer_payload(vm, buffer) else {
        return;
    };
    vm.heap.external.link_view(payload, view);
}

/// Calls `visit` for every allocated object id in the heap slabs.
#[inline(never)]
fn visit_heap_cells(vm: &Vm, mut visit: impl FnMut(ObjectId)) {
    let cells_len = vm.heap.cells.len() as u32;
    for page in 0..vm.heap.page_class.len() {
        let Some(class) = SlabClass::from_u8(vm.heap.page_class[page]) else {
            continue;
        };
        let base = page as u32 * PAGE_GRANULES;
        let stride = class.granules_per_cell();
        let mut offset = 0u32;
        while offset < PAGE_GRANULES {
            let granule = base + offset;
            offset += stride;
            if granule >= cells_len {
                break;
            }
            if let Some(id) = ObjectId::from_raw(granule)
                && vm.heap.is_live(id)
            {
                visit(id);
            }
        }
    }
}

#[inline(never)]
fn collect_heap_views(vm: &Vm, buf: ObjectId) -> Vec<ObjectId> {
    let mut views = Vec::new();
    visit_heap_cells(vm, |id| {
        if let Some((_, view)) = view_slot(vm, id)
            && view.buffer == Some(buf)
        {
            views.push(id);
        }
    });
    views
}

#[inline(never)]
fn buffer_view_targets(vm: &Vm, buf: ObjectId) -> Vec<(ObjectId, u32, u32, bool, TypedArrayData)> {
    let mut targets = Vec::new();
    if let Some(ids) = vm
        .heap
        .external
        .buffer(vm.heap.header(buf).payload as u32)
        .map(|ext| ext.views.clone())
    {
        for id in ids {
            collect_view_target(vm, buf, id, &mut targets);
        }
        return targets;
    }
    visit_heap_cells(vm, |id| collect_view_target(vm, buf, id, &mut targets));
    targets
}

#[inline(never)]
fn collect_view_target(
    vm: &Vm,
    buf: ObjectId,
    id: ObjectId,
    targets: &mut Vec<(ObjectId, u32, u32, bool, TypedArrayData)>,
) {
    let Some((payload, view)) = view_slot(vm, id) else {
        return;
    };
    if view.buffer != Some(buf) {
        return;
    }
    if vm.heap.external.view(payload).is_some() {
        return;
    }
    let header = vm.heap.header(id);
    let tracking = header.flags & VIEW_TRACKING != 0;
    targets.push((id, payload, header.aux_u32, tracking, view));
}

#[cfg(test)]
#[path = "external_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "buffer_slice_tests.rs"]
mod buffer_slice_tests;
