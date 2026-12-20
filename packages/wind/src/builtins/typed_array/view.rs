// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared TypedArray/DataView kernels, buffer metadata, and DataView builtins.

#[path = "base64_hex.rs"]
mod base64_hex;

use num_bigint::BigInt;

use crate::builtins::bigint_ops;
use crate::builtins::typed_array_ops::data_view;
use crate::builtins::typed_array_ops::{self as ops, TypedArrayKind as Kind, TypedElement};
use crate::builtins::{FALSE, R, TRUE, alloc_proto, arg, ctor, method, to_bool, to_num, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ArrayBufferData, ObjHeader, ObjectKind, SlabClass, TypedArrayData};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

/// `TypedArrayData::kind` sentinel stored by DataView instances.
pub(super) const VIEW_KIND: u8 = u8::MAX;
/// NativeFn payload tag prefix for the twelve TypedArray constructors.
pub(super) const TAG_TA: u64 = 0x100;
/// NativeFn payload tag for the ArrayBuffer constructor.
pub(super) const TAG_AB: u64 = 0x201;
/// NativeFn payload tag for the SharedArrayBuffer constructor.
pub(super) const TAG_SAB: u64 = 0x202;
/// NativeFn payload tag for the DataView constructor.
pub(super) const TAG_DV: u64 = 0x203;

const AB_RESIZABLE: u16 = 1 << 8;
const AB_SHARED: u16 = 1 << 9;
const AB_GROWABLE: u16 = 1 << 10;

/// Resolved receiver metadata for a TypedArray prototype method.
pub(super) struct ViewParts {
    pub buf: ObjectId,
    pub view: TypedArrayData,
    pub kind: Kind,
    pub proto: Option<ObjectId>,
}

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

fn new_buffer(
    vm: &mut Vm,
    len: u32,
    max: Option<u32>,
    shared: bool,
    proto: Option<ObjectId>,
) -> R<ObjectId> {
    let resizable = !shared && max.is_some();
    let growable = shared && max.is_some();
    alloc_buffer(
        vm,
        len,
        max.unwrap_or(len),
        resizable,
        shared,
        growable,
        proto,
    )
}

pub(super) fn te(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

pub(super) fn re(message: &str) -> JsError {
    JsError::new(ErrorKind::RangeError, message)
}
/// Returns the decoded buffer flags `(resizable, shared, growable, max)`.
pub(super) fn buffer_meta(vm: &Vm, id: ObjectId) -> (bool, bool, bool, u32) {
    let header = vm.heap.header(id);
    (
        header.flags & AB_RESIZABLE != 0,
        header.flags & AB_SHARED != 0,
        header.flags & AB_GROWABLE != 0,
        header.aux_u32,
    )
}
/// Returns true when `id` is a SharedArrayBuffer object.
pub(super) fn buffer_is_shared(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.header(id).flags & AB_SHARED != 0
}
/// Borrows the backing data of an ArrayBuffer object.
pub(super) fn buffer_ref(vm: &Vm, id: ObjectId) -> R<&ArrayBufferData> {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return Err(te("receiver has no ArrayBuffer data"));
    }
    let header = vm.heap.header(id);
    vm.heap
        .array_buffers
        .get_raw(header.payload as u32)
        .ok_or_else(|| te("invalid ArrayBuffer"))
}
/// Mutably borrows the backing data of an ArrayBuffer object.
pub(super) fn buffer_mut(vm: &mut Vm, id: ObjectId) -> R<&mut ArrayBufferData> {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return Err(te("receiver has no ArrayBuffer data"));
    }
    let header = vm.heap.header(id);
    vm.heap
        .array_buffers
        .get_raw_mut(header.payload as u32)
        .ok_or_else(|| te("invalid ArrayBuffer"))
}
/// Allocates an ArrayBuffer header from already-allocated bytes.
pub(super) fn alloc_buffer_parts(
    vm: &mut Vm,
    bytes: Vec<u8>,
    max: u32,
    resizable: bool,
    shared: bool,
    growable: bool,
    proto: Option<ObjectId>,
) -> ObjectId {
    let raw = vm.heap.array_buffers.alloc_raw(ArrayBufferData {
        bytes,
        detached: false,
    });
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
/// Allocates a zero-filled ArrayBuffer object.
pub(super) fn alloc_buffer(
    vm: &mut Vm,
    len: u32,
    max: u32,
    resizable: bool,
    shared: bool,
    growable: bool,
    proto: Option<ObjectId>,
) -> R<ObjectId> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len as usize)
        .map_err(|_| re("ArrayBuffer allocation failed"))?;
    bytes.resize(len as usize, 0);
    Ok(alloc_buffer_parts(
        vm, bytes, max, resizable, shared, growable, proto,
    ))
}
/// Allocates a TypedArray or DataView view object.
pub(super) fn alloc_view(
    vm: &mut Vm,
    buf: ObjectId,
    byte_offset: u32,
    length: u32,
    kind: u8,
    proto: Option<ObjectId>,
) -> ObjectId {
    let raw = vm.heap.typed_arrays.alloc_raw(TypedArrayData {
        buffer: Some(buf),
        byte_offset,
        length,
        kind,
    });
    let mut header = ObjHeader::new(ObjectKind::TypedArray);
    header.proto = proto;
    header.payload = u64::from(raw);
    vm.rooted_alloc_object(SlabClass::Class0, header)
}
/// Creates a prototype object whose properties live in dictionary storage.
pub(super) fn dict_proto(vm: &mut Vm, parent: Option<ObjectId>) -> ObjectId {
    let id = alloc_proto(vm, parent);
    let raw = vm.heap.alloc_dict(DictObject::new()).0.get();
    let mut header = vm.heap.header(id);
    header.shape = ShapeId::DICT;
    header.aux = raw;
    vm.heap.set_header(id, &header);
    id
}
/// Defines a getter accessor on a dictionary-mode prototype.
pub(super) fn define_getter(vm: &mut Vm, obj: ObjectId, name: &str, func: NativeFnPtr) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    let header = vm.heap.header(obj);
    if let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux) {
        let flags = PropertyFlags::CONFIGURABLE.union(PropertyFlags::ACCESSOR);
        dict.insert(atom, flags, native, Value::UNDEFINED);
    }
}
/// Records a constructor payload tag on a native constructor object.
pub(super) fn tag_ctor(vm: &mut Vm, value: Value, tag: u64) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.payload = tag;
        vm.heap.set_header(id, &header);
    }
}
/// Returns the native constructor receiver id when its payload tag matches.
pub(super) fn ctor_id(vm: &Vm, this: Value, expected: u64) -> R<ObjectId> {
    let id = this
        .as_object()
        .filter(|&id| {
            let header = vm.heap.header(id);
            header.kind == ObjectKind::NativeFn && header.payload == expected
        })
        .ok_or_else(|| te("constructor requires new"))?;
    Ok(id)
}
/// Reads the `prototype` property of a constructor.
pub(super) fn ctor_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor: ObjectId) -> R<ObjectId> {
    let atom = vm.atoms.intern("prototype");
    let value = get_property(vm, host, Value::from_object(ctor), atom)?;
    value.as_object().ok_or(te("bad constructor prototype"))
}
/// Converts a TypedArray constructor receiver into its constructor id and kind.
pub(super) fn ta_ctor(vm: &Vm, this: Value) -> R<(ObjectId, Kind)> {
    let id = this
        .as_object()
        .filter(|&id| {
            let header = vm.heap.header(id);
            header.kind == ObjectKind::NativeFn
                && header.payload >= TAG_TA
                && header.payload < TAG_TA + 12
        })
        .ok_or_else(|| te("constructor requires new"))?;
    let code = (vm.heap.header(id).payload - TAG_TA) as u8;
    let kind = Kind::from_code(code).ok_or_else(|| te("invalid TypedArray kind"))?;
    Ok((id, kind))
}

fn typed_parts(vm: &Vm, this: Value) -> R<(TypedArrayData, Option<ObjectId>)> {
    let bad = || te("TypedArray method receiver is invalid");
    let id = this
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::TypedArray)
        .ok_or_else(bad)?;
    let header = vm.heap.header(id);
    let view = vm
        .heap
        .typed_arrays
        .get_raw(header.payload as u32)
        .copied()
        .ok_or_else(bad)?;
    Ok((view, header.proto))
}
/// Resolves a TypedArray receiver for prototype methods.
pub(super) fn resolve_ta(vm: &Vm, this: Value) -> R<ViewParts> {
    let bad = || te("TypedArray method receiver is invalid");
    let (view, proto) = typed_parts(vm, this)?;
    let kind = Kind::from_code(view.kind).ok_or_else(bad)?;
    let buf = view.buffer.ok_or_else(bad)?;
    Ok(ViewParts {
        buf,
        view,
        kind,
        proto,
    })
}

fn resolve_dv(vm: &Vm, this: Value) -> R<(ObjectId, TypedArrayData)> {
    let (view, _) = typed_parts(vm, this)?;
    if view.kind != VIEW_KIND {
        return Err(te("DataView method receiver is invalid"));
    }
    let buf = view.buffer.ok_or_else(|| te("invalid DataView"))?;
    Ok((buf, view))
}
/// Converts a value to a JS integer index in `0..=u32::MAX` or throws RangeError.
pub(super) fn to_index(vm: &mut Vm, value: Value) -> R<u32> {
    let number = to_num(vm, value)?;
    if number.is_nan() {
        return Ok(0);
    }
    let trunc = number.trunc();
    if trunc < 0.0 || trunc > f64::from(u32::MAX) {
        return Err(re("invalid integer index"));
    }
    Ok(trunc as u32)
}
/// Normalizes a relative slice/fill index into `0..=len`.
pub(super) fn norm_rel(vm: &mut Vm, value: Value, len: u32, default: u32) -> R<u32> {
    if value.is_undefined() {
        return Ok(default);
    }
    let number = to_num(vm, value)?;
    if number.is_nan() {
        return Ok(0);
    }
    let trunc = number.trunc();
    let limit = f64::from(len);
    let index = if trunc < 0.0 {
        (limit + trunc).max(0.0)
    } else if trunc >= limit {
        limit
    } else {
        trunc
    };
    Ok(index as u32)
}
/// Resolves a possibly negative index for `at`/`with`; `None` when out of range.
pub(super) fn relative_index(vm: &mut Vm, value: Value, len: u32) -> R<Option<u32>> {
    let number = to_num(vm, value)?;
    let trunc = if number.is_nan() { 0.0 } else { number.trunc() };
    let limit = f64::from(len);
    let index = if trunc < 0.0 { limit + trunc } else { trunc };
    if index < 0.0 || index >= limit {
        return Ok(None);
    }
    Ok(Some(index as u32))
}
/// Resolves the starting index for `indexOf`/`includes`.
pub(super) fn from_start(vm: &mut Vm, value: Value, len: u32) -> R<u32> {
    if value.is_undefined() {
        return Ok(0);
    }
    norm_rel(vm, value, len, 0)
}
/// Resolves the starting index for `lastIndexOf`.
pub(super) fn from_end(vm: &mut Vm, value: Value, len: u32) -> R<Option<u32>> {
    if value.is_undefined() {
        return Ok(len.checked_sub(1));
    }
    let number = to_num(vm, value)?;
    let trunc = if number.is_nan() { 0.0 } else { number.trunc() };
    let limit = f64::from(len);
    if trunc < 0.0 {
        let index = limit + trunc;
        if index < 0.0 {
            return Ok(None);
        }
        return Ok(Some(index as u32));
    }
    if len == 0 {
        return Ok(None);
    }
    if trunc >= limit {
        return Ok(Some(len - 1));
    }
    Ok(Some(trunc as u32))
}
/// Converts a JS value into a typed array element of `kind`.
pub(super) fn value_to_element(vm: &mut Vm, kind: Kind, value: Value) -> R<TypedElement> {
    if kind.is_bigint() {
        let Some(id) = value.as_bigint() else {
            return Err(te("cannot convert non-BigInt to BigInt"));
        };
        let big = vm.heap.bigint(id).ok_or_else(|| te("invalid BigInt"))?;
        let wrapped = bigint_ops::as_uint_n(64, big);
        let raw = wrapped.to_u64_digits().1.first().copied().unwrap_or(0);
        return Ok(if kind == Kind::BigInt64 {
            TypedElement::BigInt(raw as i64)
        } else {
            TypedElement::BigUint(raw)
        });
    }
    Ok(TypedElement::Number(to_num(vm, value)?))
}
/// Converts one typed array element back into a JS value.
pub(super) fn element_to_value(vm: &mut Vm, kind: Kind, element: TypedElement) -> R<Value> {
    match element {
        TypedElement::Number(number) => Ok(Value::from_number(number)),
        TypedElement::BigInt(value) if kind.is_bigint() => {
            let id = vm.heap.alloc_bigint(BigInt::from(value));
            Ok(Value::from_bigint(id))
        }
        TypedElement::BigUint(value) if kind.is_bigint() => {
            let id = vm.heap.alloc_bigint(BigInt::from(value));
            Ok(Value::from_bigint(id))
        }
        _ => Err(te("typed array element type mismatch")),
    }
}
/// Converts a search argument without coercing it to the array's element type.
pub(super) fn search_element(vm: &Vm, kind: Kind, value: Value) -> Option<TypedElement> {
    if !kind.is_bigint() {
        return value.as_f64().map(TypedElement::Number);
    }
    let id = value.as_bigint()?;
    let big = vm.heap.bigint(id)?;
    let min = -(BigInt::from(1u8) << 63u32);
    let max = BigInt::from(u64::MAX);
    if big < &min || big > &max {
        return None;
    }
    let raw = bigint_ops::as_uint_n(64, big)
        .to_u64_digits()
        .1
        .first()
        .copied()
        .unwrap_or(0);
    if big <= &BigInt::from(i64::MAX) {
        return Some(TypedElement::BigInt(raw as i64));
    }
    Some(TypedElement::BigUint(raw))
}
/// Compares two elements with strict equality or SameValueZero.
pub(super) fn elements_equal(left: TypedElement, right: TypedElement, same_zero: bool) -> bool {
    match (left, right) {
        (TypedElement::Number(a), TypedElement::Number(b)) => {
            a == b || (same_zero && a.is_nan() && b.is_nan())
        }
        (TypedElement::BigInt(a), TypedElement::BigInt(b)) => a == b,
        (TypedElement::BigUint(a), TypedElement::BigUint(b)) => a == b,
        (TypedElement::BigInt(a), TypedElement::BigUint(b)) => a >= 0 && a as u64 == b,
        (TypedElement::BigUint(a), TypedElement::BigInt(b)) => b >= 0 && a == b as u64,
        _ => false,
    }
}
/// Copies a range of elements out of a typed array.
pub(super) fn ta_elems(vm: &Vm, parts: &ViewParts, start: u32, count: u32) -> R<Vec<TypedElement>> {
    let data = buffer_ref(vm, parts.buf)?;
    let mut out = Vec::with_capacity(count as usize);
    for index in start..start + count {
        let element = ops::get_elem(data, &parts.view, index)?
            .ok_or_else(|| te("TypedArray view is out of bounds"))?;
        out.push(element);
    }
    Ok(out)
}
/// Writes a slice of elements into a typed array.
pub(super) fn ta_store(
    vm: &mut Vm,
    parts: &ViewParts,
    start: u32,
    elements: &[TypedElement],
) -> R<()> {
    let data = buffer_mut(vm, parts.buf)?;
    for (offset, &element) in elements.iter().enumerate() {
        let index = start + offset as u32;
        if !ops::set_elem(data, &parts.view, index, element)? {
            return Err(te("TypedArray view is out of bounds"));
        }
    }
    Ok(())
}
/// Allocates a new typed array of `kind` and fills it with `elements`.
pub(super) fn alloc_ta_filled(
    vm: &mut Vm,
    kind: Kind,
    proto: Option<ObjectId>,
    elements: &[TypedElement],
) -> R<Value> {
    let length = u32::try_from(elements.len()).map_err(|_| re("TypedArray length too large"))?;
    let byte_len = length
        .checked_mul(kind.elem_size())
        .ok_or_else(|| re("TypedArray length too large"))?;
    with_roots(vm, |vm| {
        let ab_proto = vm.intrinsics.array_buffer_proto;
        let buf = alloc_buffer(vm, byte_len, byte_len, false, false, false, ab_proto)?;
        vm.root_temp(Value::from_object(buf));
        let view = alloc_view(vm, buf, 0, length, kind.code(), proto);
        let value = Value::from_object(view);
        vm.root_temp(value);
        let vd = TypedArrayData {
            buffer: Some(buf),
            byte_offset: 0,
            length,
            kind: kind.code(),
        };
        let data = buffer_mut(vm, buf)?;
        for (index, &element) in elements.iter().enumerate() {
            ops::set_elem(data, &vd, index as u32, element)?;
        }
        Ok(value)
    })
}
/// Converts source elements between two typed array kinds.
pub(super) fn convert_elems(
    source: Kind,
    target: Kind,
    elements: Vec<TypedElement>,
) -> R<Vec<TypedElement>> {
    if source.is_bigint() != target.is_bigint() {
        return Err(te("cannot convert elements between kinds"));
    }
    Ok(elements)
}
/// Reads all elements of a typed array as rooted JS values.
pub(super) fn read_values(vm: &mut Vm, parts: &ViewParts) -> R<Vec<Value>> {
    let elems = ta_elems(vm, parts, 0, parts.view.length)?;
    let mut values = Vec::with_capacity(elems.len());
    for element in elems {
        let value = element_to_value(vm, parts.kind, element)?;
        vm.root_temp(value);
        values.push(value);
    }
    Ok(values)
}

fn dv_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let ctor = ctor_id(vm, this, TAG_DV)?;
    let source = arg(args, 0);
    let Some(buf) = source
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::ArrayBuffer)
    else {
        return Err(te("DataView requires an ArrayBuffer"));
    };
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let proto = ctor_proto(vm, host, ctor)?;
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

fn dv_buffer(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let (buf, _) = resolve_dv(vm, this)?;
    Ok(Value::from_object(buf))
}

fn dv_byte_length(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let (buf, view) = resolve_dv(vm, this)?;
    if buffer_ref(vm, buf)?.detached {
        return Err(te("detached ArrayBuffer"));
    }
    Ok(Value::from_number(f64::from(view.length)))
}

fn dv_byte_offset(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let (buf, view) = resolve_dv(vm, this)?;
    if buffer_ref(vm, buf)?.detached {
        return Err(te("detached ArrayBuffer"));
    }
    Ok(Value::from_number(f64::from(view.byte_offset)))
}

fn dv_get(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> R<Value> {
    let (buf, view) = resolve_dv(vm, this)?;
    let offset = to_index(vm, arg(args, 0))?;
    let little = args.len() > 1 && to_bool(vm, arg(args, 1));
    let data = buffer_ref(vm, buf)?;
    let element = data_view::get_value(data, &view, offset, kind, little)?;
    element_to_value(vm, kind, element)
}

fn dv_set(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> R<Value> {
    let (buf, view) = resolve_dv(vm, this)?;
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
        fn register_dv_methods(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, p: Value) {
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
/// Installs the DataView prototype, methods, and constructor.
pub(super) fn install_data_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object_proto: Option<ObjectId>,
) -> ObjectId {
    let proto = dict_proto(vm, object_proto);
    let proto_value = Value::from_object(proto);
    define_getter(vm, proto, "buffer", dv_buffer);
    define_getter(vm, proto, "byteLength", dv_byte_length);
    define_getter(vm, proto, "byteOffset", dv_byte_offset);
    register_dv_methods(vm, host, proto_value);
    let ctor_value = ctor(vm, host, "DataView", dv_ctor, Some(proto));
    tag_ctor(vm, ctor_value, TAG_DV);
    base64_hex::install(vm, host);
    proto
}

pub(super) fn ta_checked(vm: &Vm, this: Value) -> R<ViewParts> {
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    if data.detached {
        return Err(te("detached ArrayBuffer"));
    }
    ops::checked_view(data, &parts.view)?;
    Ok(parts)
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
    let ctor = ctor_id(vm, this, TAG_AB)?;
    let len = if args.is_empty() {
        0
    } else {
        to_index(vm, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let proto = ctor_proto(vm, host, ctor)?;
    let id = new_buffer(vm, len, max, false, Some(proto))?;
    Ok(Value::from_object(id))
}

pub(super) fn sab_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let ctor = ctor_id(vm, this, TAG_SAB)?;
    let len = if args.is_empty() {
        0
    } else {
        to_index(vm, arg(args, 0))?
    };
    let max = max_option(vm, host, arg(args, 1), len)?;
    let proto = ctor_proto(vm, host, ctor)?;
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
    let bytes = data.bytes[start as usize..end as usize].to_vec();
    let proto = vm.intrinsics.array_buffer_proto;
    let id = alloc_buffer_parts(vm, bytes, end - start, false, false, false, proto);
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
    Ok(Value::UNDEFINED)
}

value_getter!(ta_buffer, |vm, this| {
    Ok(Value::from_object(resolve_ta(vm, this)?.buf))
});
fn ta_in_bounds(vm: &Vm, parts: &ViewParts) -> R<bool> {
    let data = buffer_ref(vm, parts.buf)?;
    Ok(ops::checked_view(data, &parts.view).is_ok())
}
value_getter!(ta_byte_length, |vm, this| {
    let parts = resolve_ta(vm, this)?;
    let size = parts.kind.elem_size();
    let len = if ta_in_bounds(vm, &parts)? {
        parts.view.length.saturating_mul(size)
    } else {
        0
    };
    Ok(Value::from_number(f64::from(len)))
});
value_getter!(ta_byte_offset, |vm, this| {
    let parts = resolve_ta(vm, this)?;
    let offset = if ta_in_bounds(vm, &parts)? {
        parts.view.byte_offset
    } else {
        0
    };
    Ok(Value::from_number(f64::from(offset)))
});
value_getter!(ta_length, |vm, this| {
    let parts = resolve_ta(vm, this)?;
    let len = if ta_in_bounds(vm, &parts)? {
        parts.view.length
    } else {
        0
    };
    Ok(Value::from_number(f64::from(len)))
});

pub(super) fn ta_at(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let Some(index) = relative_index(vm, arg(args, 0), parts.view.length)? else {
        return Ok(Value::UNDEFINED);
    };
    let data = buffer_ref(vm, parts.buf)?;
    let element = ops::get_elem(data, &parts.view, index)?
        .ok_or_else(|| te("TypedArray view is out of bounds"))?;
    element_to_value(vm, parts.kind, element)
}

pub(super) fn ta_slice(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let start = norm_rel(vm, arg(args, 0), len, 0)?;
    let end = norm_rel(vm, arg(args, 1), len, len)?.max(start);
    let elems = ta_elems(vm, &parts, start, end - start)?;
    alloc_ta_filled(vm, parts.kind, parts.proto, &elems)
}

pub(super) fn ta_fill(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let element = value_to_element(vm, parts.kind, arg(args, 0))?;
    let start = norm_rel(vm, arg(args, 1), len, 0)?;
    let end = norm_rel(vm, arg(args, 2), len, len)?;
    ops::fill(buffer_mut(vm, parts.buf)?, &parts.view, start, end, element)?;
    Ok(this)
}

pub(super) fn ta_reverse(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    ops::reverse(buffer_mut(vm, parts.buf)?, &parts.view)?;
    Ok(this)
}

pub(super) fn ta_reversed(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let mut elems = ta_elems(vm, &parts, 0, parts.view.length)?;
    elems.reverse();
    alloc_ta_filled(vm, parts.kind, parts.proto, &elems)
}
