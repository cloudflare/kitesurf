// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host-backed ArrayBuffer, TypedArray, and DataView integration.

use crate::builtins::typed_array_ops::TypedArrayKind as Kind;
use crate::builtins::R;
use crate::error::{ErrorKind, JsError};
use crate::heap::external::{ExternalBuffer, ExternalView};
use crate::heap::{ObjHeader, ObjectKind, PAGE_GRANULES, SlabClass, TypedArrayData};
use crate::host::{BufferViewSpec, HostHandle, HostHooks};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::view::{
    AB_GROWABLE, AB_RESIZABLE, AB_SHARED, VIEW_KIND, VIEW_OOB, VIEW_TRACKING, alloc_view_flags,
    buffer_meta, buffer_ref, resolve_ta,
};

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

/// Returns the host handle of an external ArrayBuffer, if it has one.
pub fn external_buffer_handle(vm: &Vm, id: ObjectId) -> Option<HostHandle> {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return None;
    }
    let payload = vm.heap.header(id).payload as u32;
    vm.heap.external.buffer(payload).map(|ext| ext.handle)
}

/// Returns the live byte length of a buffer without borrowing its bytes.
pub fn buffer_byte_len(vm: &Vm, id: ObjectId) -> usize {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return 0;
    }
    let payload = vm.heap.header(id).payload as u32;
    if let Some(ext) = vm.heap.external.buffer(payload) {
        return ext.len as usize;
    }
    vm.heap
        .array_buffers
        .get_raw(payload)
        .map_or(0, |data| data.bytes.len())
}

/// Returns the V8 handle of an external TypedArray or DataView view.
pub fn external_view_handle(vm: &Vm, id: ObjectId) -> Option<HostHandle> {
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return None;
    }
    let payload = vm.heap.header(id).payload as u32;
    vm.heap.external.view(payload).map(|view| view.handle)
}

/// Refreshes a buffer's cached length and detach state from V8.
pub fn sync_external_buffer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) {
    let Some(handle) = external_buffer_handle(vm, id) else {
        return;
    };
    let Some((len, detached)) = host.host_buffer_len(vm, handle) else {
        return;
    };
    let payload = vm.heap.header(id).payload as u32;
    let mut changed = vm.heap.external.set_len(payload, len);
    if let Some(mut data) = vm.heap.array_buffers.get_raw_mut(payload)
        && data.detached != detached
    {
        data.detached = detached;
        changed = true;
    }
    if changed {
        sync_buffer_views(vm, id);
        sync_external_views(vm, host, id);
    }
}

/// Syncs the buffer of a TypedArray receiver through the host when it is external.
pub(crate) fn sync_view_buffer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, view: ObjectId) {
    if vm.heap.kind_of(view) != ObjectKind::TypedArray {
        return;
    }
    let payload = vm.heap.header(view).payload as u32;
    if let Some(buffer) = vm
        .heap
        .typed_arrays
        .get_raw(payload)
        .and_then(|view| view.buffer)
    {
        sync_external_buffer(vm, host, buffer);
    }
}

/// Updates `view.length` and bounds flags for every Wind-owned view of `buf`.
pub(super) fn sync_buffer_views(vm: &mut Vm, buf: ObjectId) {
    let (buffer_len, detached) = {
        let Ok(data) = buffer_ref(vm, buf) else {
            return;
        };
        (buffer_byte_len(vm, buf) as u32, data.detached)
    };
    let targets = buffer_view_targets(vm, buf);
    for (id, payload, declared, tracking, view) in targets {
        let Some(kind) = Kind::from_code(view.kind) else {
            continue;
        };
        let size = kind.elem_size();
        let oob = detached
            || if tracking {
                view.byte_offset > buffer_len
            } else {
                u64::from(view.byte_offset) + u64::from(declared) * u64::from(size)
                    > u64::from(buffer_len)
            };
        let length = if detached {
            0
        } else if tracking {
            if view.byte_offset > buffer_len {
                0
            } else {
                (buffer_len - view.byte_offset) / size
            }
        } else if oob {
            0
        } else {
            declared
        };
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
}

/// Refreshes the lengths of V8-owned external views of `buf` from their V8 values.
fn sync_external_views(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, buf: ObjectId) {
    if vm.heap.kind_of(buf) != ObjectKind::ArrayBuffer {
        return;
    }
    let buffer_payload = vm.heap.header(buf).payload as u32;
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
        if vm.heap.kind_of(id) != ObjectKind::TypedArray {
            continue;
        }
        let payload = vm.heap.header(id).payload as u32;
        let Some(view) = vm.heap.typed_arrays.get_raw(payload).copied() else {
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
        if let Some(mut slot) = vm.heap.typed_arrays.get_raw_mut(payload) {
            slot.length = length;
        }
        let mut header = vm.heap.header(id);
        if oob {
            header.flags |= VIEW_OOB;
        } else {
            header.flags &= !VIEW_OOB;
        }
        vm.heap.set_header(id, &header);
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
    let raw = vm
        .heap
        .array_buffers
        .alloc_raw(crate::heap::ArrayBufferData {
            bytes: Vec::new(),
            detached: false,
        });
    vm.heap.external.insert_buffer(
        raw,
        ExternalBuffer {
            handle,
            len,
            views: Default::default(),
        },
    );
    vm.heap.ask_for_look();
    let mut header = ObjHeader::new(ObjectKind::ArrayBuffer);
    header.proto = proto;
    header.payload = u64::from(raw);
    header.aux_u32 = max;
    if resizable {
        header.flags |= AB_RESIZABLE;
    }
    if shared {
        header.flags |= AB_SHARED;
    }
    if growable {
        header.flags |= AB_GROWABLE;
    }
    vm.rooted_alloc_object(SlabClass::Class0, header)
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
pub fn alloc_external_data_view(
    vm: &mut Vm,
    buffer: ObjectId,
    byte_offset: u32,
    length: u32,
    proto: Option<ObjectId>,
    handle: HostHandle,
) -> ObjectId {
    let view = alloc_view_flags(vm, buffer, byte_offset, length, VIEW_KIND, proto, 0);
    record_external_view(vm, view, handle);
    view
}

/// Returns the kind, byte offset, length, and backing buffer of a Wind view.
pub fn view_parts(vm: &Vm, id: ObjectId) -> Option<ViewParts> {
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return None;
    }
    let payload = vm.heap.header(id).payload as u32;
    let view = vm.heap.typed_arrays.get_raw(payload)?;
    Some(ViewParts {
        buffer: view.buffer?,
        kind: view.kind,
        byte_offset: view.byte_offset,
        length: view.length,
        tracking: view_tracking(vm, id),
    })
}

/// Returns a copy of the owned bytes of an internal ArrayBuffer.
pub fn buffer_bytes(vm: &Vm, id: ObjectId) -> Option<Vec<u8>> {
    let data = buffer_ref(vm, id).ok()?;
    Some(data.bytes.clone())
}

/// Returns the kind, byte offset, and length of a Wind TypedArray or DataView.
pub fn view_info(vm: &Vm, id: ObjectId) -> Option<(u8, u32, u32)> {
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return None;
    }
    let payload = vm.heap.header(id).payload as u32;
    let view = vm.heap.typed_arrays.get_raw(payload)?;
    Some((view.kind, view.byte_offset, view.length))
}

/// Returns whether an external view tracks buffer length changes.
pub fn view_tracking(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.kind_of(id) == ObjectKind::TypedArray && vm.heap.header(id).flags & VIEW_TRACKING != 0
}

/// Returns the cached length, max, flags, and host handle of an ArrayBuffer.
pub fn buffer_info(vm: &Vm, id: ObjectId) -> Option<BufferInfo> {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return None;
    }
    let data = buffer_ref(vm, id).ok()?;
    let (resizable, shared, growable, max) = buffer_meta(vm, id);
    Some(BufferInfo {
        len: buffer_byte_len(vm, id) as u32,
        max,
        resizable,
        shared,
        growable,
        detached: data.detached,
        external: external_buffer_handle(vm, id),
    })
}

/// Turns an internal buffer into an external one, releasing its Wind bytes.
pub fn externalize_buffer(vm: &mut Vm, id: ObjectId, handle: HostHandle, len: u32) {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return;
    }
    let payload = vm.heap.header(id).payload as u32;
    if let Some(mut data) = vm.heap.array_buffers.get_raw_mut(payload) {
        data.bytes = Vec::new();
        data.detached = false;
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
pub fn record_external_view(vm: &mut Vm, view: ObjectId, handle: HostHandle) {
    if vm.heap.kind_of(view) != ObjectKind::TypedArray {
        return;
    }
    let mut header = vm.heap.header(view);
    header.payload &= 0xFFFF_FFFF;
    vm.heap.set_header(view, &header);
    let payload = vm.heap.header(view).payload as u32;
    let Some(buffer) = vm
        .heap
        .typed_arrays
        .get_raw(payload)
        .and_then(|slot| slot.buffer)
    else {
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
pub fn typed_array_proto_for_kind(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    kind: Kind,
) -> Option<ObjectId> {
    vm.intrinsics.typed_array_protos[usize::from(kind.code())]
}

/// Returns the original SharedArrayBuffer prototype, independent of globals.
pub fn shared_array_buffer_proto(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Option<ObjectId> {
    vm.intrinsics.shared_array_buffer_proto
}

/// Routes a TypedArray method on an external buffer to the host.
pub(super) fn external_typed_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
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
    host: &mut dyn HostHooks<Vm>,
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
    host: &mut dyn HostHooks<Vm>,
    buffer: ObjectId,
    start: usize,
    size: usize,
) -> Option<R<u64>> {
    let handle = external_buffer_handle(vm, buffer)?;
    let mut bytes = [0u8; 8];
    if !host.host_buffer_read(vm, handle, start as u32, &mut bytes[..size]) {
        let error = JsError::new(ErrorKind::TypeError, "TypedArray view is out of bounds");
        return Some(Err(error));
    }
    Some(Ok(bytes[..size]
        .iter()
        .rev()
        .fold(0u64, |raw, &byte| (raw << 8) | u64::from(byte))))
}

/// Writes a little-endian Atomics value to an external buffer.
pub(crate) fn external_atomic_write(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    buffer: ObjectId,
    start: usize,
    size: usize,
    raw: u64,
) -> Option<R<()>> {
    let handle = external_buffer_handle(vm, buffer)?;
    let mut bytes = [0u8; 8];
    let mut value = raw;
    for byte in &mut bytes[..size] {
        *byte = value as u8;
        value >>= 8;
    }
    if !host.host_buffer_write(vm, handle, start as u32, &bytes[..size]) {
        let error = JsError::new(ErrorKind::TypeError, "TypedArray view is out of bounds");
        return Some(Err(error));
    }
    Some(Ok(()))
}

/// Adds a view id to its external buffer's view list when the buffer is external.
pub(super) fn register_buffer_view(vm: &mut Vm, buffer: ObjectId, view: ObjectId) {
    if vm.heap.kind_of(buffer) != ObjectKind::ArrayBuffer {
        return;
    }
    let payload = vm.heap.header(buffer).payload as u32;
    vm.heap.external.link_view(payload, view);
}

fn collect_heap_views(vm: &Vm, buf: ObjectId) -> Vec<ObjectId> {
    let mut views = Vec::new();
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
            let Some(id) = ObjectId::from_raw(granule) else {
                continue;
            };
            if vm.heap.kind_of(id) != ObjectKind::TypedArray {
                continue;
            }
            let payload = vm.heap.header(id).payload as u32;
            if vm
                .heap
                .typed_arrays
                .get_raw(payload)
                .is_some_and(|view| view.buffer == Some(buf))
            {
                views.push(id);
            }
        }
    }
    views
}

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
            let Some(id) = ObjectId::from_raw(granule) else {
                continue;
            };
            collect_view_target(vm, buf, id, &mut targets);
        }
    }
    targets
}

fn collect_view_target(
    vm: &Vm,
    buf: ObjectId,
    id: ObjectId,
    targets: &mut Vec<(ObjectId, u32, u32, bool, TypedArrayData)>,
) {
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return;
    }
    let header = vm.heap.header(id);
    let payload = header.payload as u32;
    let Some(view) = vm.heap.typed_arrays.get_raw(payload).copied() else {
        return;
    };
    if view.buffer != Some(buf) || view.kind == VIEW_KIND {
        return;
    }
    if vm.heap.external.view(payload).is_some() {
        return;
    }
    let tracking = header.flags & VIEW_TRACKING != 0;
    targets.push((id, payload, header.aux_u32, tracking, view));
}

#[cfg(test)]
#[path = "external_tests.rs"]
mod tests;
