// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DataView, ArrayBuffer, and SharedArrayBuffer prototype builtins.

use super::bytes::{copy_between, copy_bytes};
use super::view::{
    TAG_AB, TAG_DV, TAG_SAB, VIEW_KIND, alloc_buffer_parts, alloc_immutable_buffer_parts,
    alloc_view, alloc_view_tracked, buffer_byte_len, buffer_is_immutable, buffer_is_shared,
    buffer_meta, buffer_mut, buffer_ref, ctor_or_super_proto, dv_bounds, element_to_value,
    external_buffer_call, external_buffer_handle, install_method_with_length, new_buffer, norm_rel,
    re, require_ctor_context, sync_buffer_views, sync_external_buffer, te, to_index,
    value_to_element,
};
use crate::atom::Atom;
use crate::builtins::proxy::is_constructor_value;
use crate::builtins::symbol::SYMBOL_SPECIES;
use crate::builtins::typed_array_ops::data_view;
use crate::builtins::typed_array_ops::TypedArrayKind as Kind;
use crate::builtins::{FALSE, R, TRUE, arg, to_bool, to_num, with_roots};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, construct_value_inner, get_property};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

pub(super) fn dv_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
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
        let offset = if args.len() > 1 {
            to_index(vm, host, arg(args, 1))?
        } else {
            0
        };
        let (total, detached) = {
            let data = buffer_ref(vm, buf)?;
            (buffer_byte_len(vm, buf), data.is_detached())
        };
        if detached {
            return Err(te("detached ArrayBuffer"));
        }
        let explicit = args.get(2).is_some_and(|value| !value.is_undefined());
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
        let current = {
            let data = buffer_ref(vm, buf)?;
            if data.is_detached() {
                return Err(te("detached ArrayBuffer"));
            }
            buffer_byte_len(vm, buf) as u32
        };
        if tracking && offset > current {
            return Err(re("DataView bounds out of range"));
        }
        if !tracking && end > current as usize {
            return Err(re("DataView bounds out of range"));
        }
        let view = if tracking {
            let auto = current.saturating_sub(offset);
            alloc_view_tracked(vm, buf, offset, auto, VIEW_KIND, Some(proto))
        } else {
            alloc_view(vm, buf, offset, length, VIEW_KIND, Some(proto))
        };
        Ok(Value::from_object(view))
    })
}

pub(super) fn dv_buffer(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let (buf, _, _) = super::view::resolve_dv(vm, this)?;
    Ok(Value::from_object(buf))
}

pub(super) fn dv_byte_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let (buf, _, _) = super::view::resolve_dv(vm, this)?;
    sync_external_buffer(vm, host, buf);
    let (_, view, tracking) = super::view::resolve_dv(vm, this)?;
    let view = dv_bounds(vm, buf, view, tracking)?;
    Ok(Value::from_number(f64::from(view.length())))
}

pub(super) fn dv_byte_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let (buf, _, _) = super::view::resolve_dv(vm, this)?;
    sync_external_buffer(vm, host, buf);
    let (_, view, tracking) = super::view::resolve_dv(vm, this)?;
    let view = dv_bounds(vm, buf, view, tracking)?;
    Ok(Value::from_number(f64::from(view.byte_offset())))
}

const MAX_INDEX: f64 = 9_007_199_254_740_991.0;

fn dv_index(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<f64> {
    let number = to_num(vm, host, value)?;
    if number.is_nan() {
        return Ok(0.0);
    }
    let trunc = number.trunc();
    if !(0.0..=MAX_INDEX).contains(&trunc) {
        return Err(re("invalid integer index"));
    }
    Ok(trunc)
}

fn dv_get(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value], kind: Kind) -> R<Value> {
    let (buf, _, _) = super::view::resolve_dv(vm, this)?;
    let offset = dv_index(vm, host, arg(args, 0))?;
    let little = args.len() > 1 && to_bool(vm, arg(args, 1));
    sync_external_buffer(vm, host, buf);
    let (_, view, tracking) = super::view::resolve_dv(vm, this)?;
    let view = dv_bounds(vm, buf, view, tracking)?;
    if offset > f64::from(u32::MAX) {
        return Err(re("Offset is outside the bounds of the DataView"));
    }
    if let Some(handle) = external_buffer_handle(vm, buf) {
        let size = kind.elem_size() as usize;
        let start = view.byte_offset() as usize + offset as usize;
        if start
            .checked_add(size)
            .is_none_or(|end| end > buffer_byte_len(vm, buf))
        {
            return Err(re("Offset is outside the bounds of the DataView"));
        }
        let mut bytes = [0u8; 8];
        if !host.host_buffer_read(vm, handle, start as u32, &mut bytes[..size]) {
            return Err(re("Offset is outside the bounds of the DataView"));
        }
        let element = data_view::get_value_bytes(kind, &bytes[..size], little);
        return element_to_value(vm, kind, element);
    }
    let data = buffer_ref(vm, buf)?;
    let element = data_view::get_value(data, &view, offset as u32, kind, little)?;
    element_to_value(vm, kind, element)
}

fn dv_set(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value], kind: Kind) -> R<Value> {
    let (buf, _, _) = super::view::resolve_dv(vm, this)?;
    if buffer_is_immutable(vm, buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    let offset = dv_index(vm, host, arg(args, 0))?;
    let little = args.len() > 2 && to_bool(vm, arg(args, 2));
    let element = value_to_element(vm, host, kind, arg(args, 1))?;
    sync_external_buffer(vm, host, buf);
    let (_, view, tracking) = super::view::resolve_dv(vm, this)?;
    let view = dv_bounds(vm, buf, view, tracking)?;
    if offset > f64::from(u32::MAX) {
        return Err(re("Offset is outside the bounds of the DataView"));
    }
    if let Some(handle) = external_buffer_handle(vm, buf) {
        let size = kind.elem_size() as usize;
        let start = view.byte_offset() as usize + offset as usize;
        if start
            .checked_add(size)
            .is_none_or(|end| end > buffer_byte_len(vm, buf))
        {
            return Err(re("Offset is outside the bounds of the DataView"));
        }
        let mut bytes = [0u8; 8];
        data_view::set_value_bytes(kind, element, &mut bytes[..size], little)?;
        if !host.host_buffer_write(vm, handle, start as u32, &bytes[..size]) {
            return Err(re("Offset is outside the bounds of the DataView"));
        }
        return Ok(Value::UNDEFINED);
    }
    let mut data = buffer_mut(vm, buf)?;
    data_view::set_value(&mut data, &view, offset as u32, kind, little, element)?;
    Ok(Value::UNDEFINED)
}

macro_rules! dv_accessors {
    ($($get:ident, $set:ident, $gn:literal, $sn:literal => $kind:ident;)+) => {
        $(
            fn $get(vm: &mut Vm, h: &mut dyn HostHooks<Vm>, this: Value, a: &[Value]) -> R<Value> {
                dv_get(vm, h, this, a, Kind::$kind)
            }
            fn $set(vm: &mut Vm, h: &mut dyn HostHooks<Vm>, this: Value, a: &[Value]) -> R<Value> {
                dv_set(vm, h, this, a, Kind::$kind)
            }
        )+
        pub(super) fn register_dv_methods(
            vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, p: Value
        ) {
            $(
                install_method_with_length(vm, p, $gn, $get, 1);
                install_method_with_length(vm, p, $sn, $set, 2);
            )+
        }
    };
}

dv_accessors! {
    dv_get_int8, dv_set_int8, "getInt8", "setInt8" => Int8;
    dv_get_uint8, dv_set_uint8, "getUint8", "setUint8" => Uint8;
    dv_get_int16, dv_set_int16, "getInt16", "setInt16" => Int16;
    dv_get_uint16, dv_set_uint16, "getUint16", "setUint16" => Uint16;
    dv_get_int32, dv_set_int32, "getInt32", "setInt32" => Int32;
    dv_get_uint32, dv_set_uint32, "getUint32", "setUint32" => Uint32;
    dv_get_float16, dv_set_float16, "getFloat16", "setFloat16" => Float16;
    dv_get_float32, dv_set_float32, "getFloat32", "setFloat32" => Float32;
    dv_get_float64, dv_set_float64, "getFloat64", "setFloat64" => Float64;
    dv_get_big_int64, dv_set_big_int64, "getBigInt64", "setBigInt64" => BigInt64;
    dv_get_big_uint64, dv_set_big_uint64, "getBigUint64", "setBigUint64" => BigUint64;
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
fn to_index_wide(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u64> {
    const MAX_INDEX: f64 = 9_007_199_254_740_991.0;
    let number = to_num(vm, host, value)?;
    if number.is_nan() {
        return Ok(0);
    }
    let trunc = number.trunc();
    if !(0.0..=MAX_INDEX).contains(&trunc) {
        return Err(re("Invalid array buffer length"));
    }
    Ok(trunc as u64)
}

fn max_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    len: u64,
) -> R<Option<u64>> {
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

pub(super) fn ab_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = if args.is_empty() {
        0
    } else {
        to_index_wide(vm, host, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let default = vm.intrinsics.array_buffer_proto;
    let proto = ctor_or_super_proto(vm, host, this, TAG_AB, default)?;
    let len = u32::try_from(len).map_err(|_| re("ArrayBuffer allocation failed"))?;
    let max = match max {
        Some(max) => Some(u32::try_from(max).map_err(|_| re("ArrayBuffer allocation failed"))?),
        None => None,
    };
    let id = new_buffer(vm, len, max, false, Some(proto))?;
    Ok(Value::from_object(id))
}

pub(super) fn sab_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = if args.is_empty() {
        0
    } else {
        to_index_wide(vm, host, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let default = vm.intrinsics.shared_array_buffer_proto;
    let proto = ctor_or_super_proto(vm, host, this, TAG_SAB, default)?;
    let len = u32::try_from(len).map_err(|_| re("SharedArrayBuffer allocation failed"))?;
    let max = match max {
        Some(max) => {
            Some(u32::try_from(max).map_err(|_| re("SharedArrayBuffer allocation failed"))?)
        }
        None => None,
    };
    let id = new_buffer(vm, len, max, true, Some(proto))?;
    Ok(Value::from_object(id))
}

fn buffer_info(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    shared: bool,
) -> R<(usize, bool, bool, bool, u32)> {
    let id = buffer_receiver(vm, this, shared)?;
    sync_external_buffer(vm, host, id);
    let data = buffer_ref(vm, id)?;
    let detached = data.is_detached();
    let (resizable, _, growable, max) = buffer_meta(vm, id);
    Ok((buffer_byte_len(vm, id), detached, resizable, growable, max))
}

macro_rules! value_getter {
    ($name:ident, |$vm:ident, $host:ident, $this:ident| $body:expr) => {
        pub(super) fn $name(v: &mut Vm, h: HostRef<'_>, t: Value, _: &[Value]) -> R<Value> {
            let $vm = v;
            let $host = h;
            let $this = t;
            $body
        }
    };
}

value_getter!(ab_byte_length, |vm, host, this| {
    let (len, detached, ..) = buffer_info(vm, host, this, false)?;
    Ok(Value::from_number(if detached { 0.0 } else { len as f64 }))
});
value_getter!(ab_max_byte_length, |vm, host, this| {
    let (len, detached, resizable, _, max) = buffer_info(vm, host, this, false)?;
    let max = if resizable { max } else { len as u32 };
    let max = if detached { 0 } else { max };
    Ok(Value::from_number(f64::from(max)))
});
value_getter!(ab_resizable, |vm, host, this| {
    let (_, _, resizable, _, _) = buffer_info(vm, host, this, false)?;
    Ok(if resizable { TRUE } else { FALSE })
});
value_getter!(ab_detached, |vm, host, this| {
    let (_, detached, _, _, _) = buffer_info(vm, host, this, false)?;
    Ok(if detached { TRUE } else { FALSE })
});
value_getter!(ab_immutable, |vm, _host, this| {
    let id = buffer_receiver(vm, this, false)?;
    Ok(if buffer_is_immutable(vm, id) {
        TRUE
    } else {
        FALSE
    })
});
value_getter!(sab_byte_length, |vm, host, this| {
    let (len, _, _, _, _) = buffer_info(vm, host, this, true)?;
    Ok(Value::from_number(len as f64))
});
value_getter!(sab_max_byte_length, |vm, host, this| {
    let (len, _, _, growable, max) = buffer_info(vm, host, this, true)?;
    let max = if growable { max } else { len as u32 };
    Ok(Value::from_number(f64::from(max)))
});
value_getter!(sab_growable, |vm, host, this| {
    let (_, _, _, growable, _) = buffer_info(vm, host, this, true)?;
    Ok(if growable { TRUE } else { FALSE })
});

pub(super) fn ab_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    if let Some(result) = external_buffer_call(vm, host, this, "slice", args) {
        return result;
    }
    sync_external_buffer(vm, host, id);
    let (detached, total) = {
        let data = buffer_ref(vm, id)?;
        (data.is_detached(), buffer_byte_len(vm, id) as u32)
    };
    if detached {
        return Err(te("detached ArrayBuffer"));
    }
    let start = norm_rel(vm, host, arg(args, 0), total, 0)?;
    let end = norm_rel(vm, host, arg(args, 1), total, total)?;
    let new_len = end.saturating_sub(start);
    if buffer_ref(vm, id)?.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    let default = default_buffer_ctor(vm, "ArrayBuffer")?;
    let species = array_buffer_species(vm, host, this, default)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(species);
        let value = Value::from_number(f64::from(new_len));
        let result = construct_value_inner(vm, host, species, &[value])?;
        vm.root_temp(result);
        let new_id = result
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
            .ok_or_else(|| te("species constructor returned a non-ArrayBuffer"))?;
        if buffer_is_shared(vm, new_id) {
            return Err(te("species returned a SharedArrayBuffer"));
        }
        if new_id == id {
            return Err(te("species returned the same ArrayBuffer"));
        }
        sync_external_buffer(vm, host, new_id);
        let new_total = {
            let data = buffer_ref(vm, new_id)?;
            if data.is_detached() {
                return Err(te("detached ArrayBuffer"));
            }
            if buffer_is_immutable(vm, new_id) {
                return Err(te("immutable ArrayBuffer"));
            }
            buffer_byte_len(vm, new_id) as u32
        };
        if new_total < new_len {
            return Err(te("species returned an ArrayBuffer that is too small"));
        }
        sync_external_buffer(vm, host, id);
        let (detached, avail) = {
            let data = buffer_ref(vm, id)?;
            (data.is_detached(), buffer_byte_len(vm, id))
        };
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

fn default_buffer_ctor(vm: &mut Vm, name: &str) -> R<Value> {
    let ctor = if name == "SharedArrayBuffer" {
        vm.intrinsics.shared_array_buffer_ctor
    } else {
        vm.intrinsics.array_buffer_ctor
    };
    ctor.map(Value::from_object)
        .ok_or_else(|| te("missing buffer constructor"))
}

fn array_buffer_species(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    default: Value,
) -> R<Value> {
    let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
    let ctor = get_property(vm, host, this, ctor_atom)?;
    if ctor.is_undefined() {
        return Ok(default);
    }
    if !ctor.is_object() {
        return Err(te("constructor is not an object"));
    }
    let species_atom = Atom::from_symbol(SYMBOL_SPECIES);
    let species = get_property(vm, host, ctor, species_atom)?;
    if species.is_nullish() {
        return Ok(default);
    }
    if !is_constructor_value(vm, species) {
        return Err(te("species constructor is not a constructor"));
    }
    Ok(species)
}

pub(super) fn ab_slice_to_immutable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    if let Some(result) = external_buffer_call(vm, host, this, "sliceToImmutable", args) {
        return result;
    }
    sync_external_buffer(vm, host, id);
    let (detached, total) = {
        let data = buffer_ref(vm, id)?;
        (data.is_detached(), buffer_byte_len(vm, id) as u32)
    };
    if detached {
        return Err(te("detached ArrayBuffer"));
    }
    let start = norm_rel(vm, host, arg(args, 0), total, 0)?;
    let end = norm_rel(vm, host, arg(args, 1), total, total)?;
    let new_len = end.saturating_sub(start);
    sync_external_buffer(vm, host, id);
    let (detached, current) = {
        let data = buffer_ref(vm, id)?;
        (data.is_detached(), buffer_byte_len(vm, id) as u32)
    };
    if detached {
        return Err(te("detached ArrayBuffer"));
    }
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

pub(super) fn ab_resize(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    if external_buffer_handle(vm, id).is_some() {
        if let Some(result) = external_buffer_call(vm, host, this, "resize", args) {
            return result;
        }
        return Err(te("host cannot resize ArrayBuffer"));
    }
    let (resizable, _, _, max) = buffer_meta(vm, id);
    if !resizable {
        return Err(te("ArrayBuffer is not resizable"));
    }
    let new_len = to_index(vm, host, arg(args, 0))?;
    data_view::resize(&mut *buffer_mut(vm, id)?, new_len, Some(max))?;
    sync_buffer_views(vm, id);
    Ok(Value::UNDEFINED)
}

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

fn transfer_builtin(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
    keep_resizable: bool,
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    if external_buffer_handle(vm, id).is_some() {
        let method = if keep_resizable {
            "transfer"
        } else {
            "transferToFixedLength"
        };
        if let Some(result) = external_buffer_call(vm, host, this, method, args) {
            return result;
        }
        return Err(te("host cannot transfer ArrayBuffer"));
    }
    let (id, new_len) = transfer_state(vm, host, this, args)?;
    let (resizable, _, _, max) = buffer_meta(vm, id);
    let keep = keep_resizable && resizable;
    let moved = data_view::transfer(&mut *buffer_mut(vm, id)?, new_len, keep.then_some(max))?;
    sync_buffer_views(vm, id);
    let proto = vm.intrinsics.array_buffer_proto;
    let (out_max, out_resizable) = if keep { (max, true) } else { (new_len, false) };
    let next = alloc_buffer_parts(vm, moved, out_max, out_resizable, false, false, proto);
    Ok(Value::from_object(next))
}

pub(super) fn ab_transfer_immutable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let receiver = buffer_receiver(vm, this, false)?;
    if external_buffer_handle(vm, receiver).is_some() {
        if let Some(result) = external_buffer_call(vm, host, this, "transferToImmutable", args) {
            return result;
        }
        return Err(te("host cannot transfer immutable ArrayBuffer"));
    }
    let (id, new_len) = transfer_state(vm, host, this, args)?;
    let moved = data_view::transfer(&mut *buffer_mut(vm, id)?, new_len, None)?;
    sync_buffer_views(vm, id);
    let proto = vm.intrinsics.array_buffer_proto;
    let next = alloc_immutable_buffer_parts(vm, moved, new_len, proto);
    Ok(Value::from_object(next))
}

pub(super) fn ab_transfer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    transfer_builtin(vm, host, this, args, true)
}

pub(super) fn ab_to_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    transfer_builtin(vm, host, this, args, false)
}

pub(super) fn ab_is_view(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    _: Value,
    args: &[Value],
) -> R<Value> {
    let is_view = arg(args, 0)
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::TypedArray);
    Ok(if is_view { TRUE } else { FALSE })
}

pub(super) fn sab_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, true)?;
    if let Some(result) = external_buffer_call(vm, host, this, "slice", args) {
        return result;
    }
    sync_external_buffer(vm, host, id);
    let total = buffer_byte_len(vm, id) as u32;
    let start = norm_rel(vm, host, arg(args, 0), total, 0)?;
    let end = norm_rel(vm, host, arg(args, 1), total, total)?.max(start);
    let new_len = end - start;
    let default = default_buffer_ctor(vm, "SharedArrayBuffer")?;
    let species = array_buffer_species(vm, host, this, default)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(species);
        let length_value = Value::from_number(f64::from(new_len));
        let result = construct_value_inner(vm, host, species, &[length_value])?;
        vm.root_temp(result);
        if result.as_object() == Some(id) {
            return Err(te("species returned the same SharedArrayBuffer"));
        }
        let new_id = result
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
            .ok_or_else(|| te("species constructor returned a non-SharedArrayBuffer"))?;
        if !buffer_is_shared(vm, new_id) {
            return Err(te("species returned a non-SharedArrayBuffer"));
        }
        sync_external_buffer(vm, host, new_id);
        let new_total = {
            let data = buffer_ref(vm, new_id)?;
            if data.is_detached() {
                return Err(te("detached ArrayBuffer"));
            }
            buffer_byte_len(vm, new_id) as u32
        };
        if new_total < new_len {
            return Err(te("species returned a SharedArrayBuffer that is too small"));
        }
        if new_len > 0 {
            copy_between(vm, host, id, start as usize, new_id, 0, new_len as usize)?;
        }
        Ok(result)
    })
}

pub(super) fn sab_grow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, true)?;
    if external_buffer_handle(vm, id).is_some() {
        if let Some(result) = external_buffer_call(vm, host, this, "grow", args) {
            return result;
        }
        return Err(te("host cannot grow SharedArrayBuffer"));
    }
    let (_, _, growable, max) = buffer_meta(vm, id);
    if !growable {
        return Err(te("SharedArrayBuffer is not growable"));
    }
    let new_len = to_index(vm, host, arg(args, 0))?;
    let current = buffer_byte_len(vm, id) as u32;
    if new_len < current || new_len > max {
        return Err(re("invalid SharedArrayBuffer length"));
    }
    data_view::resize(&mut *buffer_mut(vm, id)?, new_len, Some(max))?;
    sync_buffer_views(vm, id);
    Ok(Value::UNDEFINED)
}
