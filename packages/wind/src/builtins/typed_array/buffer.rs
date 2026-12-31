// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DataView, ArrayBuffer, and SharedArrayBuffer prototype builtins.

use alloc::format;
use alloc::vec::Vec;

use super::bytes::{copy_between, copy_bytes};
use super::view::{
    AB_IMMUTABLE, TAG_AB, TAG_DV, TAG_SAB, VIEW_KIND, VIEW_OOB, VIEW_TRACKING, alloc_buffer,
    alloc_buffer_header, alloc_immutable_buffer_parts, alloc_view_flags, bounded_trunc,
    buffer_byte_len, buffer_is_immutable, buffer_is_shared, buffer_meta, buffer_mut, buffer_ref,
    buffer_state, ctor_or_super_proto, dv_bounds, element_to_value, external_buffer_call,
    external_buffer_handle, norm_rel, re, require_ctor_context, species_constructor,
    sync_buffer_views, sync_external_buffer, te, to_index, value_to_element,
};
use crate::builtins::meta::{MethodSpec, install_methods};
use crate::builtins::object::b;
use crate::builtins::proxy::is_constructor_value;
use crate::builtins::typed_array_ops::data_view;
use crate::builtins::typed_array_ops::{TypedArrayKind as Kind, TypedElement};
use crate::builtins::{R, arg, to_bool, with_roots};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, construct_value_inner, get_property};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;
fn is_ctor(vm: &mut Vm, value: Value) -> R<bool> {
    Ok(is_constructor_value(vm, value))
}
const MAX_INDEX: f64 = 9_007_199_254_740_991.0;
const OFFSET_OOB: &str = "Offset is outside the bounds of the DataView";

#[inline(never)]
pub(super) fn dv_ctor(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let source = arg(args, 0);
    let default = vm.intrinsics.data_view_proto;
    require_ctor_context(vm, this, TAG_DV, default)?;
    let Some(buf) = source
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
    else {
        return Err(te(
            "First argument to DataView constructor must be an ArrayBuffer",
        ));
    };
    sync_external_buffer(vm, host, buf);
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let offset = if arg(args, 1).is_undefined() {
            0
        } else {
            to_index(vm, host, arg(args, 1))?
        };
        let (total, detached) = buffer_state(vm, buf)?;
        if detached {
            return Err(te("detached ArrayBuffer"));
        }
        let explicit = !arg(args, 2).is_undefined();
        let length = if explicit {
            to_index(vm, host, arg(args, 2))?
        } else {
            total.saturating_sub(offset as usize) as u32
        };
        let end = (offset as usize)
            .checked_add(length as usize)
            .ok_or_else(|| re("DataView bounds out of range"))?;
        if offset as usize > total || end > total {
            return Err(re("DataView bounds out of range"));
        }
        let (resizable, _, growable, _) = buffer_meta(vm, buf);
        let tracking = !explicit && (resizable || growable);
        let proto = ctor_or_super_proto(vm, host, this, TAG_DV, default)?;
        let (current, detached) = buffer_state(vm, buf)?;
        if detached {
            return Err(te("detached ArrayBuffer"));
        }
        let current = current as u32;
        if tracking && offset > current {
            return Err(re("DataView bounds out of range"));
        }
        if !tracking && end > current as usize {
            return Err(re("DataView bounds out of range"));
        }
        let length = if tracking {
            current.saturating_sub(offset)
        } else {
            length
        };
        let flags = if tracking { VIEW_TRACKING } else { 0 };
        let view = alloc_view_flags(vm, buf, offset, length, VIEW_KIND, Some(proto), flags);
        Ok(Value::from_object(view))
    })
}

pub(super) fn dv_buffer(vm: &mut Vm, _: HostRef<'_>, this: Value, _: &[Value]) -> R<Value> {
    let (buf, _, _) = super::view::resolve_dv(vm, this)?;
    Ok(Value::from_object(buf))
}

#[optimize(size)]
fn dv_recheck(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    buf: ObjectId,
    view: crate::heap::TypedArrayData,
    tracking: bool,
) -> R<crate::heap::TypedArrayData> {
    sync_external_buffer(vm, host, buf);
    let (view, tracking) = if vm.heap.external.has_host_objects() {
        if this
            .as_object()
            .is_some_and(|id| vm.heap.header(id).flags & VIEW_OOB != 0)
        {
            return Err(te("DataView is out of bounds"));
        }
        let (_, view, tracking) = super::view::resolve_dv(vm, this)?;
        (view, tracking)
    } else {
        (view, tracking)
    };
    dv_bounds(vm, buf, view, tracking)
}

#[optimize(size)]
pub(super) fn dv_field(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    _: &[Value],
    magic: u16,
) -> R<Value> {
    let (buf, view, tracking) = super::view::resolve_dv(vm, this)?;
    let view = dv_recheck(vm, host, this, buf, view, tracking)?;
    let value = if magic == 0 {
        view.length
    } else {
        view.byte_offset
    };
    Ok(Value::from_number(f64::from(value)))
}

#[derive(Clone, Copy)]
enum DvOp {
    Get,
    Set(TypedElement),
}

fn dv_access(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    let Some(kind) = Kind::from_code((magic / 2) as u8) else {
        return Err(te("invalid DataView kind"));
    };
    let set = magic & 1 != 0;
    let (buf, view, tracking) = super::view::resolve_dv(vm, this)?;
    if set && buffer_is_immutable(vm, buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    let offset_arg = arg(args, 0);
    let offset = match offset_arg.as_i32() {
        Some(index) if index >= 0 => f64::from(index),
        Some(_) => return Err(re("invalid integer index")),
        None => bounded_trunc(vm, host, offset_arg, MAX_INDEX, "invalid integer index")?,
    };
    let little_arg = if set { 2 } else { 1 };
    let little = args.len() > little_arg && to_bool(vm, arg(args, little_arg));
    let op = if set {
        DvOp::Set(value_to_element(vm, host, kind, arg(args, 1))?)
    } else {
        DvOp::Get
    };
    let view = dv_recheck(vm, host, this, buf, view, tracking)?;
    if offset > f64::from(u32::MAX) {
        return Err(re(OFFSET_OOB));
    }
    let offset = offset as u32;
    let size = kind.elem_size() as usize;
    let offset_end = (offset as usize)
        .checked_add(size)
        .ok_or_else(|| re(OFFSET_OOB))?;
    if offset_end > view.length as usize {
        return Err(re(OFFSET_OOB));
    }
    let start = (view.byte_offset as usize)
        .checked_add(offset as usize)
        .ok_or_else(|| re(OFFSET_OOB))?;
    if let Some(handle) = external_buffer_handle(vm, buf) {
        if start
            .checked_add(size)
            .is_none_or(|end| end > buffer_byte_len(vm, buf))
        {
            return Err(re(OFFSET_OOB));
        }
        let mut bytes = [0u8; 8];
        match op {
            DvOp::Get => {
                if !host.host_buffer_read(vm, handle, start as u32, &mut bytes[..size]) {
                    return Err(re(OFFSET_OOB));
                }
                let element = data_view::get_value_bytes(kind, &bytes[..size], little);
                return element_to_value(vm, kind, element);
            }
            DvOp::Set(element) => {
                data_view::set_value_bytes(kind, element, &mut bytes[..size], little)?;
                if !host.host_buffer_write(vm, handle, start as u32, &bytes[..size]) {
                    return Err(re(OFFSET_OOB));
                }
                return Ok(Value::UNDEFINED);
            }
        }
    }
    match op {
        DvOp::Get => {
            let (element, committed) = {
                let data = buffer_ref(vm, buf)?;
                let element = data_view::get_value_at(data, start, size, kind, little)?;
                (element, data.committed_len())
            };
            let end = start + size;
            if end > committed {
                let slot = vm.heap.header(buf).payload as u32;
                let _ = vm.heap.note_lazy_miss(slot, end);
            }
            element_to_value(vm, kind, element)
        }
        DvOp::Set(element) => {
            let mut raw = [0u8; 8];
            data_view::set_value_bytes(kind, element, &mut raw[..size], little)?;
            let slot = vm.heap.header(buf).payload as u32;
            match vm
                .heap
                .write_array_buffer_element(slot, start, &raw[..size])
            {
                Some(true) => Ok(Value::UNDEFINED),
                Some(false) => Err(re("ArrayBuffer allocation failed")),
                None => Err(te(OFFSET_OOB)),
            }
        }
    }
}

const fn dv_magic(kind: Kind, set: bool) -> u16 {
    kind.code() as u16 * 2 + if set { 1 } else { 0 }
}

/// DataView accessors in installation order; magic is `kind * 2 + is_set`.
const DV_METHODS: &[MethodSpec] = &[
    MethodSpec::magic_named("getInt8", dv_access, dv_magic(Kind::Int8, false), 1),
    MethodSpec::magic_named("setInt8", dv_access, dv_magic(Kind::Int8, true), 2),
    MethodSpec::magic_named("getUint8", dv_access, dv_magic(Kind::Uint8, false), 1),
    MethodSpec::magic_named("setUint8", dv_access, dv_magic(Kind::Uint8, true), 2),
    MethodSpec::magic_named("getInt16", dv_access, dv_magic(Kind::Int16, false), 1),
    MethodSpec::magic_named("setInt16", dv_access, dv_magic(Kind::Int16, true), 2),
    MethodSpec::magic_named("getUint16", dv_access, dv_magic(Kind::Uint16, false), 1),
    MethodSpec::magic_named("setUint16", dv_access, dv_magic(Kind::Uint16, true), 2),
    MethodSpec::magic_named("getInt32", dv_access, dv_magic(Kind::Int32, false), 1),
    MethodSpec::magic_named("setInt32", dv_access, dv_magic(Kind::Int32, true), 2),
    MethodSpec::magic_named("getUint32", dv_access, dv_magic(Kind::Uint32, false), 1),
    MethodSpec::magic_named("setUint32", dv_access, dv_magic(Kind::Uint32, true), 2),
    MethodSpec::magic_named("getFloat16", dv_access, dv_magic(Kind::Float16, false), 1),
    MethodSpec::magic_named("setFloat16", dv_access, dv_magic(Kind::Float16, true), 2),
    MethodSpec::magic_named("getFloat32", dv_access, dv_magic(Kind::Float32, false), 1),
    MethodSpec::magic_named("setFloat32", dv_access, dv_magic(Kind::Float32, true), 2),
    MethodSpec::magic_named("getFloat64", dv_access, dv_magic(Kind::Float64, false), 1),
    MethodSpec::magic_named("setFloat64", dv_access, dv_magic(Kind::Float64, true), 2),
    MethodSpec::magic_named("getBigInt64", dv_access, dv_magic(Kind::BigInt64, false), 1),
    MethodSpec::magic_named("setBigInt64", dv_access, dv_magic(Kind::BigInt64, true), 2),
    MethodSpec::magic_named(
        "getBigUint64",
        dv_access,
        dv_magic(Kind::BigUint64, false),
        1,
    ),
    MethodSpec::magic_named(
        "setBigUint64",
        dv_access,
        dv_magic(Kind::BigUint64, true),
        2,
    ),
];

#[inline(never)]
pub(super) fn register_dv_methods(vm: &mut Vm, host: HostRef<'_>, p: Value) {
    install_methods(vm, host, p, DV_METHODS);
}

fn buffer_receiver(vm: &Vm, this: Value, shared: bool) -> R<ObjectId> {
    let id = this
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
        .ok_or_else(|| te("receiver is not an ArrayBuffer"))?;
    if buffer_is_shared(vm, id) != shared {
        return Err(te("receiver has the wrong buffer kind"));
    }
    Ok(id)
}

/// ToIndex that keeps the full 2^53 - 1 range for buffer lengths.
fn to_index_wide(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u64> {
    Ok(bounded_trunc(vm, host, value, MAX_INDEX, "Invalid array buffer length")? as u64)
}

#[optimize(size)]
fn slice_bounds(vm: &mut Vm, host: HostRef<'_>, args: &[Value], total: u32) -> R<(u32, u32)> {
    let start = norm_rel(vm, host, arg(args, 0), total, 0)?;
    let end = norm_rel(vm, host, arg(args, 1), total, total)?;
    Ok((start, end))
}

fn max_option(vm: &mut Vm, host: HostRef<'_>, options: Value, len: u64) -> R<Option<u64>> {
    if !options.is_object() {
        return Ok(None);
    }
    let atom = vm.atoms.intern("maxByteLength");
    let value = get_property(vm, host, options, atom)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let max = to_index_wide(vm, host, value)?;
    if max < len {
        return Err(re("maxByteLength is too small"));
    }
    Ok(Some(max))
}

#[inline(never)]
fn buffer_ctor(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
    shared: bool,
    tag: u64,
) -> R<Value> {
    let len = if args.is_empty() {
        0
    } else {
        to_index_wide(vm, host, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let default = if shared {
        vm.intrinsics.shared_array_buffer_proto
    } else {
        vm.intrinsics.array_buffer_proto
    };
    let proto = ctor_or_super_proto(vm, host, this, tag, default)?;
    let message = if shared {
        "SharedArrayBuffer allocation failed"
    } else {
        "ArrayBuffer allocation failed"
    };
    let len = u32::try_from(len).map_err(|_| re(message))?;
    let max = max
        .map(u32::try_from)
        .transpose()
        .map_err(|_| re(message))?;
    let limit = crate::heap::data::MAX_ARRAY_BUFFER_BYTES;
    if len > limit || max.is_some_and(|m| m > limit) {
        return Err(re(message));
    }
    let resizable = !shared && max.is_some();
    let growable = shared && max.is_some();
    let id = alloc_buffer(
        vm,
        host,
        len,
        max.unwrap_or(len),
        resizable,
        shared,
        growable,
        Some(proto),
    )?;
    Ok(Value::from_object(id))
}

#[inline(never)]
pub(super) fn ab_ctor(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    buffer_ctor(vm, host, this, args, false, TAG_AB)
}

#[inline(never)]
pub(super) fn sab_ctor(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    buffer_ctor(vm, host, this, args, true, TAG_SAB)
}

fn buffer_info(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    shared: bool,
) -> R<(usize, bool, bool, bool, u32)> {
    let id = buffer_receiver(vm, this, shared)?;
    sync_external_buffer(vm, host, id);
    let (len, detached) = buffer_state(vm, id)?;
    let (resizable, _, growable, max) = buffer_meta(vm, id);
    Ok((len, detached, resizable, growable, max))
}

/// Reads a buffer field by magic tag: 0/5 byteLength, 1/6 maxByteLength,
/// 2 resizable, 3 detached, 4 immutable, 7 growable.
pub(super) fn buffer_field_getter(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    _: &[Value],
    magic: u16,
) -> R<Value> {
    if magic == 4 {
        let id = buffer_receiver(vm, this, false)?;
        return Ok(b(buffer_is_immutable(vm, id)));
    }
    let shared = magic >= 5;
    let (len, detached, resizable, growable, max) = buffer_info(vm, host, this, shared)?;
    Ok(match magic {
        0 => Value::from_number(if detached { 0.0 } else { len as f64 }),
        1 => {
            let max = if resizable { max } else { len as u32 };
            Value::from_number(f64::from(if detached { 0 } else { max }))
        }
        2 => b(resizable),
        3 => b(detached),
        5 => Value::from_number(len as f64),
        6 => {
            let max = if growable { max } else { len as u32 };
            Value::from_number(f64::from(max))
        }
        _ => b(growable),
    })
}

fn buffer_slice(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
    shared: bool,
) -> R<Value> {
    let id = buffer_receiver(vm, this, shared)?;
    if let Some(result) = external_buffer_call(vm, host, this, "slice", args) {
        return result;
    }
    sync_external_buffer(vm, host, id);
    let (total, detached) = buffer_state(vm, id)?;
    if !shared && detached {
        return Err(te("detached ArrayBuffer"));
    }
    let total = total as u32;
    let (start, end) = slice_bounds(vm, host, args, total)?;
    let new_len = end.saturating_sub(start);
    if !shared && buffer_ref(vm, id)?.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    let ctor = if shared {
        vm.intrinsics.shared_array_buffer_ctor
    } else {
        vm.intrinsics.array_buffer_ctor
    };
    let default = ctor
        .map(Value::from_object)
        .ok_or_else(|| te("missing buffer constructor"))?;
    let species = species_constructor(vm, host, this, default, is_ctor)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(species);
        let length_value = Value::from_number(f64::from(new_len));
        let result = construct_value_inner(vm, host, species, &[length_value])?;
        vm.root_temp(result);
        let kind_name = if shared {
            "SharedArrayBuffer"
        } else {
            "ArrayBuffer"
        };
        if result.as_object() == Some(id) {
            return Err(te(&format!("species returned the same {kind_name}")));
        }
        let new_id = result
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
            .ok_or_else(|| te(&format!("species constructor returned a non-{kind_name}")))?;
        if shared && !buffer_is_shared(vm, new_id) {
            return Err(te("species returned a non-SharedArrayBuffer"));
        }
        if !shared && buffer_is_shared(vm, new_id) {
            return Err(te("species returned a SharedArrayBuffer"));
        }
        let data = buffer_ref(vm, new_id)?;
        if !shared && data.is_detached() {
            return Err(te("detached ArrayBuffer"));
        }
        sync_external_buffer(vm, host, new_id);
        let (new_total, new_detached) = buffer_state(vm, new_id)?;
        if new_detached {
            return Err(te("detached ArrayBuffer"));
        }
        if !shared && buffer_is_immutable(vm, new_id) {
            return Err(te("immutable ArrayBuffer"));
        }
        if new_total < new_len as usize {
            let what = if shared {
                "a SharedArrayBuffer"
            } else {
                "an ArrayBuffer"
            };
            return Err(te(&format!("species returned {what} that is too small")));
        }
        sync_external_buffer(vm, host, id);
        let (avail, detached) = buffer_state(vm, id)?;
        if detached {
            return Err(te("detached ArrayBuffer"));
        }
        let from = (start as usize).min(avail);
        let to = (start as usize).saturating_add(new_len as usize).min(avail);
        if to > from {
            copy_between(vm, host, id, from, new_id, 0, to - from)?;
        }
        Ok(result)
    })
}

pub(super) fn ab_slice(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    buffer_slice(vm, host, this, args, false)
}

pub(super) fn sab_slice(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    buffer_slice(vm, host, this, args, true)
}

/// Syncs an external buffer and returns its live length, rejecting detached buffers.
#[optimize(size)]
fn synced_buffer_len(vm: &mut Vm, host: HostRef<'_>, id: ObjectId) -> R<u32> {
    sync_external_buffer(vm, host, id);
    let data = buffer_ref(vm, id)?;
    if data.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    Ok(buffer_byte_len(vm, id) as u32)
}

pub(super) fn ab_slice_to_immutable(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    if let Some(result) = external_buffer_call(vm, host, this, "sliceToImmutable", args) {
        return result;
    }
    let total = synced_buffer_len(vm, host, id)?;
    let (start, end) = slice_bounds(vm, host, args, total)?;
    let new_len = end.saturating_sub(start);
    let current = synced_buffer_len(vm, host, id)?;
    if current < end {
        return Err(re("ArrayBuffer length is smaller than resolved end"));
    }
    let bytes = if new_len == 0 {
        Vec::new()
    } else {
        copy_bytes(vm, host, id, start as usize, new_len as usize)?
    };
    let proto = vm.intrinsics.array_buffer_proto;
    let id = alloc_immutable_buffer_parts(vm, bytes, new_len, proto);
    Ok(Value::from_object(id))
}

fn reserve_resize_lazy(
    vm: &mut Vm,
    host: HostRef<'_>,
    id: ObjectId,
    new_len: u32,
    shared: bool,
) -> R<()> {
    let slot = vm.heap.header(id).payload as u32;
    let Some(data) = vm.heap.array_buffers.get_raw(slot) else {
        return Ok(());
    };
    if !data.is_local() {
        return Ok(());
    }
    let old_lazy = data.lazy_logical_bytes();
    let old_committed = data.committed_len();
    let new = new_len as usize;
    let min = crate::heap::data::LAZY_BUFFER_MIN;
    let lazy = if data.is_lazy() {
        new >= min && new > old_committed
    } else {
        new > old_committed && new >= min && new - old_committed >= min
    };
    let new_lazy = if lazy { u64::from(new_len) } else { 0 };
    if new_lazy > old_lazy {
        super::bytes::reserve_lazy_budget(vm, host, new_lazy - old_lazy, Some(id), shared)?;
    }
    Ok(())
}

fn ensure_resize_room(vm: &mut Vm, id: ObjectId, new_len: u32) {
    let slot = vm.heap.header(id).payload as u32;
    let Some(data) = vm.heap.array_buffers.get_raw(slot) else {
        return;
    };
    if !data.is_owned() {
        return;
    }
    let old_len = data.len();
    let new_len = new_len as usize;
    let min = crate::heap::data::LAZY_BUFFER_MIN;
    let stays_owned = !(new_len > old_len && new_len >= min && new_len - old_len >= min);
    let plan = if stays_owned && new_len > old_len && new_len >= 128 * 1024 {
        Some((data.bytes.as_ptr() as usize, old_len))
    } else {
        None
    };
    if let Some((ptr, old_len)) = plan {
        vm.heap.ensure_growth_room_below(ptr, old_len, new_len);
    }
}

#[inline(never)]
pub(super) fn ab_resize(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    if let Some(result) = external_buffer_call(vm, host, this, "resize", args) {
        return result;
    }
    if external_buffer_handle(vm, id).is_some() {
        return Err(te("host cannot resize ArrayBuffer"));
    }
    let (resizable, _, _, max) = buffer_meta(vm, id);
    if !resizable {
        return Err(te("ArrayBuffer is not resizable"));
    }
    let new_len = to_index(vm, host, arg(args, 0))?;
    if new_len > crate::heap::data::MAX_ARRAY_BUFFER_BYTES {
        return Err(re("new ArrayBuffer length exceeds maxByteLength"));
    }
    reserve_resize_lazy(vm, host, id, new_len, false)?;
    ensure_resize_room(vm, id, new_len);
    data_view::resize(&mut *buffer_mut(vm, id)?, new_len, Some(max))?;
    sync_buffer_views(vm, id);
    Ok(Value::UNDEFINED)
}

#[inline(never)]
fn transfer_state(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
) -> R<(ObjectId, u32)> {
    let id = buffer_receiver(vm, this, false)?;
    sync_external_buffer(vm, host, id);
    let current = buffer_byte_len(vm, id) as u32;
    let new_len = if arg(args, 0).is_undefined() {
        current
    } else {
        to_index(vm, host, arg(args, 0))?
    };
    sync_external_buffer(vm, host, id);
    if buffer_ref(vm, id)?.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    if buffer_is_immutable(vm, id) {
        return Err(te("immutable ArrayBuffer"));
    }
    Ok((id, new_len))
}

#[derive(Clone, Copy)]
enum TransferMode {
    Resizable,
    Fixed,
    Immutable,
}

#[inline(never)]
fn transfer_builtin(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
    mode: TransferMode,
) -> R<Value> {
    let external_method = match mode {
        TransferMode::Resizable => "transfer",
        TransferMode::Fixed => "transferToFixedLength",
        TransferMode::Immutable => "transferToImmutable",
    };
    if let Ok(id) = buffer_receiver(vm, this, false)
        && external_buffer_handle(vm, id).is_some()
    {
        return match external_buffer_call(vm, host, this, external_method, args) {
            Some(result) => result,
            None => Err(te("host cannot transfer ArrayBuffer")),
        };
    }
    let (id, new_len) = transfer_state(vm, host, this, args)?;
    if new_len > crate::heap::data::MAX_ARRAY_BUFFER_BYTES {
        return Err(re("ArrayBuffer allocation failed"));
    }
    let (old_lazy, old_committed) = {
        let data = buffer_ref(vm, id)?;
        (data.lazy_logical_bytes(), data.committed_len())
    };
    let min = crate::heap::data::LAZY_BUFFER_MIN;
    let new_lazy = if new_len as usize >= min && new_len as usize > old_committed {
        u64::from(new_len)
    } else {
        0
    };
    if new_lazy > old_lazy {
        super::bytes::reserve_lazy_budget(vm, host, new_lazy - old_lazy, Some(id), false)?;
    }
    if buffer_ref(vm, id)?.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    let (resizable, _, _, max) = buffer_meta(vm, id);
    let keep = matches!(mode, TransferMode::Resizable) && resizable;
    let moved = data_view::transfer_data(&mut *buffer_mut(vm, id)?, new_len, keep.then_some(max))?;
    sync_buffer_views(vm, id);
    let raw = vm.heap.array_buffers.alloc_raw(moved);
    vm.heap.notice_buffers();
    let proto = vm.intrinsics.array_buffer_proto;
    let (out_max, out_resizable) = if keep { (max, true) } else { (new_len, false) };
    let next = alloc_buffer_header(vm, raw, out_max, out_resizable, false, false, proto);
    if matches!(mode, TransferMode::Immutable) {
        let mut header = vm.heap.header(next);
        header.flags |= AB_IMMUTABLE;
        vm.heap.set_header(next, &header);
    }
    Ok(Value::from_object(next))
}

#[inline(never)]
pub(super) fn ab_transfer_immutable(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    transfer_builtin(vm, host, this, args, TransferMode::Immutable)
}

#[inline(never)]
pub(super) fn ab_transfer(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    transfer_builtin(vm, host, this, args, TransferMode::Resizable)
}

#[inline(never)]
pub(super) fn ab_to_fixed(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    transfer_builtin(vm, host, this, args, TransferMode::Fixed)
}

pub(super) fn ab_is_view(vm: &mut Vm, _: HostRef<'_>, _: Value, args: &[Value]) -> R<Value> {
    let is_view = arg(args, 0)
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::TypedArray);
    Ok(b(is_view))
}

#[inline(never)]
pub(super) fn sab_grow(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let id = buffer_receiver(vm, this, true)?;
    if let Some(result) = external_buffer_call(vm, host, this, "grow", args) {
        return result;
    }
    if external_buffer_handle(vm, id).is_some() {
        return Err(te("host cannot grow SharedArrayBuffer"));
    }
    let (_, _, growable, max) = buffer_meta(vm, id);
    if !growable {
        return Err(te("SharedArrayBuffer is not growable"));
    }
    let new_len = to_index(vm, host, arg(args, 0))?;
    if new_len > crate::heap::data::MAX_ARRAY_BUFFER_BYTES {
        return Err(re("invalid SharedArrayBuffer length"));
    }
    let current = buffer_byte_len(vm, id) as u32;
    if new_len < current || new_len > max {
        return Err(re("invalid SharedArrayBuffer length"));
    }
    reserve_resize_lazy(vm, host, id, new_len, true)?;
    ensure_resize_room(vm, id, new_len);
    data_view::resize(&mut *buffer_mut(vm, id)?, new_len, Some(max))?;
    sync_buffer_views(vm, id);
    Ok(Value::UNDEFINED)
}
