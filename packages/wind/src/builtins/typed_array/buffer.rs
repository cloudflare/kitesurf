// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DataView, ArrayBuffer, and SharedArrayBuffer prototype builtins.

use super::view::{
    TAG_AB, TAG_DV, TAG_SAB, VIEW_KIND, alloc_buffer_parts, alloc_view, buffer_is_shared,
    buffer_meta, buffer_mut, buffer_ref, ctor_or_super_proto, element_to_value, new_buffer,
    norm_rel, re, sync_buffer_views, te, to_index, value_to_element,
};
use crate::builtins::typed_array_ops::data_view;
use crate::builtins::typed_array_ops::TypedArrayKind as Kind;
use crate::builtins::{FALSE, R, TRUE, arg, method, to_bool, with_roots};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

pub(super) fn dv_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    let Some(buf) = source
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
    else {
        return Err(te("DataView requires an ArrayBuffer"));
    };
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let default = vm.intrinsics.data_view_proto;
        let proto = ctor_or_super_proto(vm, host, this, TAG_DV, default)?;
        let total = buffer_ref(vm, buf)?.bytes.len();
        if buffer_ref(vm, buf)?.detached {
            return Err(te("detached ArrayBuffer"));
        }
        let offset = if args.len() > 1 {
            to_index(vm, arg(args, 1))?
        } else {
            0
        };
        let length = if args.get(2).is_some_and(|value| !value.is_undefined()) {
            to_index(vm, arg(args, 2))?
        } else {
            total.saturating_sub(offset as usize) as u32
        };
        let end = (offset as usize)
            .checked_add(length as usize)
            .ok_or_else(|| re("DataView bounds out of range"))?;
        if offset as usize > total || end > total {
            return Err(re("DataView bounds out of range"));
        }
        let view = alloc_view(vm, buf, offset, length, VIEW_KIND, Some(proto));
        Ok(Value::from_object(view))
    })
}

pub(super) fn dv_buffer(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let (buf, _) = super::view::resolve_dv(vm, this)?;
    Ok(Value::from_object(buf))
}

pub(super) fn dv_byte_length(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let (buf, view) = super::view::resolve_dv(vm, this)?;
    if buffer_ref(vm, buf)?.detached {
        return Err(te("detached ArrayBuffer"));
    }
    Ok(Value::from_number(f64::from(view.length)))
}

pub(super) fn dv_byte_offset(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let (buf, view) = super::view::resolve_dv(vm, this)?;
    if buffer_ref(vm, buf)?.detached {
        return Err(te("detached ArrayBuffer"));
    }
    Ok(Value::from_number(f64::from(view.byte_offset)))
}

fn dv_get(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> R<Value> {
    let (buf, view) = super::view::resolve_dv(vm, this)?;
    let offset = to_index(vm, arg(args, 0))?;
    let little = args.len() > 1 && to_bool(vm, arg(args, 1));
    let data = buffer_ref(vm, buf)?;
    let element = data_view::get_value(data, &view, offset, kind, little)?;
    element_to_value(vm, kind, element)
}

fn dv_set(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> R<Value> {
    let (buf, view) = super::view::resolve_dv(vm, this)?;
    let offset = to_index(vm, arg(args, 0))?;
    let little = args.len() > 2 && to_bool(vm, arg(args, 2));
    let element = value_to_element(vm, kind, arg(args, 1))?;
    let data = buffer_mut(vm, buf)?;
    data_view::set_value(data, &view, offset, kind, little, element)?;
    Ok(Value::UNDEFINED)
}

macro_rules! dv_accessors {
    ($($get:ident, $set:ident, $gn:literal, $sn:literal => $kind:ident;)+) => {
        $(
            fn $get(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, a: &[Value]) -> R<Value> {
                dv_get(vm, this, a, Kind::$kind)
            }
            fn $set(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, a: &[Value]) -> R<Value> {
                dv_set(vm, this, a, Kind::$kind)
            }
        )+
        pub(super) fn register_dv_methods(
            vm: &mut Vm, host: &mut dyn HostHooks<Vm>, p: Value
        ) {
            $(
                method(vm, host, p, $gn, $get);
                method(vm, host, p, $sn, $set);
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

fn named_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Option<ObjectId> {
    let atom = vm.atoms.intern(name);
    let ctor = vm.global_binding(atom).map(|binding| binding.value);
    let ctor = ctor.filter(|value| value.is_object())?;
    let proto_atom = vm.atoms.intern("prototype");
    get_property(vm, host, ctor, proto_atom)
        .ok()
        .and_then(|value| value.as_object())
}

fn max_option(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    len: u32,
) -> R<Option<u32>> {
    if options.is_undefined() || options.is_null() {
        return Ok(None);
    }
    if !options.is_object() {
        return Err(te("options must be an object"));
    }
    let atom = vm.atoms.intern("maxByteLength");
    let value = get_property(vm, host, options, atom)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let max = to_index(vm, value)?;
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
        to_index(vm, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let default = vm.intrinsics.array_buffer_proto;
    let proto = ctor_or_super_proto(vm, host, this, TAG_AB, default)?;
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
        to_index(vm, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let default = named_proto(vm, host, "SharedArrayBuffer");
    let proto = ctor_or_super_proto(vm, host, this, TAG_SAB, default)?;
    let id = new_buffer(vm, len, max, true, Some(proto))?;
    Ok(Value::from_object(id))
}

fn buffer_info(vm: &Vm, this: Value, shared: bool) -> R<(usize, bool, bool, bool, u32)> {
    let id = buffer_receiver(vm, this, shared)?;
    let data = buffer_ref(vm, id)?;
    let (resizable, _, growable, max) = buffer_meta(vm, id);
    Ok((data.bytes.len(), data.detached, resizable, growable, max))
}

macro_rules! value_getter {
    ($name:ident, |$vm:ident, $this:ident| $body:expr) => {
        pub(super) fn $name(v: &mut Vm, _: HostRef<'_>, t: Value, _: &[Value]) -> R<Value> {
            let $vm = v;
            let $this = t;
            $body
        }
    };
}

value_getter!(ab_byte_length, |vm, this| {
    let (len, detached, ..) = buffer_info(vm, this, false)?;
    Ok(Value::from_number(if detached { 0.0 } else { len as f64 }))
});
value_getter!(ab_max_byte_length, |vm, this| {
    let (len, detached, resizable, _, max) = buffer_info(vm, this, false)?;
    let max = if resizable { max } else { len as u32 };
    let max = if detached { 0 } else { max };
    Ok(Value::from_number(f64::from(max)))
});
value_getter!(ab_resizable, |vm, this| {
    let (_, _, resizable, _, _) = buffer_info(vm, this, false)?;
    Ok(if resizable { TRUE } else { FALSE })
});
value_getter!(ab_detached, |vm, this| {
    let (_, detached, _, _, _) = buffer_info(vm, this, false)?;
    Ok(if detached { TRUE } else { FALSE })
});
value_getter!(sab_byte_length, |vm, this| {
    let (len, _, _, _, _) = buffer_info(vm, this, true)?;
    Ok(Value::from_number(len as f64))
});
value_getter!(sab_max_byte_length, |vm, this| {
    let (len, _, _, growable, max) = buffer_info(vm, this, true)?;
    let max = if growable { max } else { len as u32 };
    Ok(Value::from_number(f64::from(max)))
});
value_getter!(sab_growable, |vm, this| {
    let (_, _, _, growable, _) = buffer_info(vm, this, true)?;
    Ok(if growable { TRUE } else { FALSE })
});

pub(super) fn ab_slice(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    let (detached, total) = {
        let data = buffer_ref(vm, id)?;
        (data.detached, data.bytes.len() as u32)
    };
    if detached {
        return Err(te("detached ArrayBuffer"));
    }
    let start = norm_rel(vm, arg(args, 0), total, 0)?;
    let end = norm_rel(vm, arg(args, 1), total, total)?.max(start);
    let data = buffer_ref(vm, id)?;
    if data.detached {
        return Err(te("detached ArrayBuffer"));
    }
    let new_len = end - start;
    let mut bytes = vec![0u8; new_len as usize];
    let avail = data.bytes.len();
    let copy_start = (start as usize).min(avail);
    let copy_end = (end as usize).min(avail);
    if copy_end > copy_start {
        let count = copy_end - copy_start;
        bytes[..count].copy_from_slice(&data.bytes[copy_start..copy_end]);
    }
    let proto = vm.intrinsics.array_buffer_proto;
    let id = alloc_buffer_parts(vm, bytes, new_len, false, false, false, proto);
    Ok(Value::from_object(id))
}

pub(super) fn ab_resize(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    let (resizable, _, _, max) = buffer_meta(vm, id);
    if !resizable {
        return Err(te("ArrayBuffer is not resizable"));
    }
    let new_len = to_index(vm, arg(args, 0))?;
    data_view::resize(buffer_mut(vm, id)?, new_len, Some(max))?;
    sync_buffer_views(vm, id);
    Ok(Value::UNDEFINED)
}

fn transfer_builtin(vm: &mut Vm, this: Value, args: &[Value], keep_resizable: bool) -> R<Value> {
    let id = buffer_receiver(vm, this, false)?;
    let data = buffer_ref(vm, id)?;
    if data.detached {
        return Err(te("detached ArrayBuffer"));
    }
    let current = data.bytes.len() as u32;
    let (resizable, _, _, max) = buffer_meta(vm, id);
    let new_len = if arg(args, 0).is_undefined() {
        current
    } else {
        to_index(vm, arg(args, 0))?
    };
    let keep = keep_resizable && resizable;
    let moved = data_view::transfer(buffer_mut(vm, id)?, new_len, keep.then_some(max))?;
    sync_buffer_views(vm, id);
    let proto = vm.intrinsics.array_buffer_proto;
    let (out_max, out_resizable) = if keep { (max, true) } else { (new_len, false) };
    let next = alloc_buffer_parts(vm, moved.bytes, out_max, out_resizable, false, false, proto);
    Ok(Value::from_object(next))
}

pub(super) fn ab_transfer(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    transfer_builtin(vm, this, args, true)
}

pub(super) fn ab_to_fixed(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    transfer_builtin(vm, this, args, false)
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
    let total = buffer_ref(vm, id)?.bytes.len() as u32;
    let start = norm_rel(vm, arg(args, 0), total, 0)?;
    let end = norm_rel(vm, arg(args, 1), total, total)?.max(start);
    let data = buffer_ref(vm, id)?;
    let bytes = data.bytes[start as usize..end as usize].to_vec();
    let proto = named_proto(vm, host, "SharedArrayBuffer");
    let id = alloc_buffer_parts(vm, bytes, end - start, false, true, false, proto);
    Ok(Value::from_object(id))
}

pub(super) fn sab_grow(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let id = buffer_receiver(vm, this, true)?;
    let (_, _, growable, max) = buffer_meta(vm, id);
    if !growable {
        return Err(te("SharedArrayBuffer is not growable"));
    }
    let new_len = to_index(vm, arg(args, 0))?;
    let current = buffer_ref(vm, id)?.bytes.len() as u32;
    if new_len < current || new_len > max {
        return Err(re("invalid SharedArrayBuffer length"));
    }
    data_view::resize(buffer_mut(vm, id)?, new_len, Some(max))?;
    sync_buffer_views(vm, id);
    Ok(Value::UNDEFINED)
}
