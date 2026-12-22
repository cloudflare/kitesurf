// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared TypedArray/DataView kernels, buffer metadata, and DataView builtins.

#[path = "base64_hex.rs"]
mod base64_hex;

use num_bigint::BigInt;

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::builtins::convert::to_primitive;
use crate::builtins::object::{define_data, set_function_meta};
use crate::builtins::typed_array_ops::{self as ops, TypedArrayKind as Kind, TypedElement};
use crate::builtins::{R, alloc_proto, arg, ctor, set_prop, to_bool, to_num, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ArrayBufferData, ObjHeader, ObjectKind, PAGE_GRANULES, SlabClass, TypedArrayData};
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
const VIEW_TRACKING: u16 = 1 << 11;
const VIEW_OOB: u16 = 1 << 12;
const AB_IMMUTABLE: u16 = 1 << 13;

/// Resolved receiver metadata for a TypedArray prototype method.
pub(super) struct ViewParts {
    pub buf: ObjectId,
    pub view: TypedArrayData,
    pub kind: Kind,
    pub proto: Option<ObjectId>,
    pub oob: bool,
    pub tracking: bool,
}

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

pub(super) fn new_buffer(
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
/// Returns true when `id` is an immutable ArrayBuffer object.
pub(crate) fn buffer_is_immutable(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.header(id).flags & AB_IMMUTABLE != 0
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
pub(super) fn buffer_mut(
    vm: &mut Vm,
    id: ObjectId,
) -> R<crate::heap::ArenaMut<'_, ArrayBufferData>> {
    if vm.heap.kind_of(id) != ObjectKind::ArrayBuffer {
        return Err(te("receiver has no ArrayBuffer data"));
    }
    let header = vm.heap.header(id);
    if header.flags & AB_IMMUTABLE != 0 {
        return Err(te("immutable ArrayBuffer"));
    }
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
/// Allocates an immutable fixed-length ArrayBuffer from existing bytes.
pub(super) fn alloc_immutable_buffer_parts(
    vm: &mut Vm,
    bytes: Vec<u8>,
    max: u32,
    proto: Option<ObjectId>,
) -> ObjectId {
    let id = alloc_buffer_parts(vm, bytes, max, false, false, false, proto);
    let mut header = vm.heap.header(id);
    header.flags |= AB_IMMUTABLE;
    vm.heap.set_header(id, &header);
    id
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
    alloc_view_flags(vm, buf, byte_offset, length, kind, proto, 0)
}

fn alloc_view_flags(
    vm: &mut Vm,
    buf: ObjectId,
    byte_offset: u32,
    length: u32,
    kind: u8,
    proto: Option<ObjectId>,
    extra_flags: u16,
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
    header.aux_u32 = length;
    header.flags |= extra_flags;
    vm.rooted_alloc_object(SlabClass::Class0, header)
}

/// Allocates a length-tracking TypedArray view over a resizable buffer.
pub(super) fn alloc_view_tracked(
    vm: &mut Vm,
    buf: ObjectId,
    byte_offset: u32,
    length: u32,
    kind: u8,
    proto: Option<ObjectId>,
) -> ObjectId {
    alloc_view_flags(vm, buf, byte_offset, length, kind, proto, VIEW_TRACKING)
}

/// Updates `view.length` and bounds flags for every view of `buf`.
pub(super) fn sync_buffer_views(vm: &mut Vm, buf: ObjectId) {
    let (buffer_len, detached) = {
        let Ok(data) = buffer_ref(vm, buf) else {
            return;
        };
        (data.bytes.len() as u32, data.detached)
    };
    let mut targets = Vec::new();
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
            let header = vm.heap.header(id);
            let payload = header.payload as u32;
            let Some(view) = vm.heap.typed_arrays.get_raw(payload).copied() else {
                continue;
            };
            if view.buffer != Some(buf) || view.kind == VIEW_KIND {
                continue;
            }
            let tracking = header.flags & VIEW_TRACKING != 0;
            targets.push((id, payload, header.aux_u32, tracking, view));
        }
    }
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
        } else {
            header.flags &= !VIEW_OOB;
        }
        vm.heap.set_header(id, &header);
    }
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
    install_getter_atom(vm, obj, atom, &format!("get {name}"), func);
}
/// Defines a getter accessor under an explicit atom and function display name.
pub(super) fn install_getter_atom(
    vm: &mut Vm,
    obj: ObjectId,
    atom: Atom,
    display: &str,
    func: NativeFnPtr,
) {
    let native = vm.register_native(atom, func);
    set_function_meta(vm, native, display, 0);
    let header = vm.heap.header(obj);
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) {
        let flags = PropertyFlags::CONFIGURABLE.union(PropertyFlags::ACCESSOR);
        dict.insert(atom, flags, native, Value::UNDEFINED);
    }
}

/// Registers a non-constructor method with an explicit spec `length`.
pub(super) fn install_method_with_length(
    vm: &mut Vm,
    target: Value,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    let Some(target_id) = target.as_object() else {
        return;
    };
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    set_function_meta(vm, native, name, length);
    if let Some(id) = native.as_object() {
        let mut header = vm.heap.header(id);
        header.flags &= !crate::heap::FLAG_CTOR;
        header.flags |= crate::builtins::FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
    }
    let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    let _ = define_data(vm, target_id, atom, native, flags);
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
    let flags = this
        .as_object()
        .map(|id| vm.heap.header(id).flags)
        .unwrap_or(0);
    Ok(ViewParts {
        buf,
        view,
        kind,
        proto,
        oob: flags & VIEW_OOB != 0,
        tracking: flags & VIEW_TRACKING != 0,
    })
}

pub(super) fn super_proto_for(vm: &Vm, this: Value, base_proto: ObjectId) -> Option<ObjectId> {
    let id = this.as_object()?;
    let header = vm.heap.header(id);
    if matches!(
        header.kind,
        ObjectKind::NativeFn | ObjectKind::Closure | ObjectKind::BoundFn
    ) {
        return None;
    }
    let direct = header.proto?;
    let mut current = Some(direct);
    while let Some(proto) = current {
        if proto == base_proto {
            return Some(direct);
        }
        current = vm.heap.header(proto).proto;
    }
    None
}

pub(super) fn ctor_or_super_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    tag: u64,
    default: Option<ObjectId>,
) -> R<ObjectId> {
    if let Ok(ctor) = ctor_id(vm, this, tag) {
        return ctor_proto(vm, host, ctor);
    }
    default
        .and_then(|base| super_proto_for(vm, this, base))
        .ok_or_else(|| te("constructor requires new"))
}

/// Verifies the receiver can act as a `new` target without reading `prototype`.
pub(super) fn require_ctor_context(
    vm: &Vm,
    this: Value,
    tag: u64,
    default: Option<ObjectId>,
) -> R<()> {
    if ctor_id(vm, this, tag).is_ok()
        || default.is_some_and(|base| super_proto_for(vm, this, base).is_some())
    {
        return Ok(());
    }
    Err(te("constructor requires new"))
}

pub(super) fn lock_ctor_prototype(vm: &mut Vm, ctor: Value, proto: ObjectId) {
    if let Some(id) = ctor.as_object() {
        let atom = vm.atoms.intern("prototype");
        let _ = define_data(vm, id, atom, Value::from_object(proto), PropertyFlags::NONE);
    }
}

pub(super) fn resolve_dv(vm: &Vm, this: Value) -> R<(ObjectId, TypedArrayData, bool)> {
    let (view, _) = typed_parts(vm, this)?;
    if view.kind != VIEW_KIND {
        return Err(te("DataView method receiver is invalid"));
    }
    let buf = view.buffer.ok_or_else(|| te("invalid DataView"))?;
    let tracking = this
        .as_object()
        .is_some_and(|id| vm.heap.header(id).flags & VIEW_TRACKING != 0);
    Ok((buf, view, tracking))
}
/// Checks a DataView's backing buffer and returns its current bounds.
pub(super) fn dv_bounds(
    vm: &Vm,
    buf: ObjectId,
    mut view: TypedArrayData,
    tracking: bool,
) -> R<TypedArrayData> {
    let data = buffer_ref(vm, buf)?;
    if data.detached {
        return Err(te("detached ArrayBuffer"));
    }
    let total = data.bytes.len();
    let offset = view.byte_offset as usize;
    if tracking {
        let Some(remaining) = total.checked_sub(offset) else {
            return Err(te("DataView is out of bounds"));
        };
        view.length = u32::try_from(remaining).map_err(|_| re("DataView length is too large"))?;
        return Ok(view);
    }
    if offset.saturating_add(view.length as usize) > total {
        return Err(te("DataView is out of bounds"));
    }
    Ok(view)
}
/// Converts a value to a JS integer index in `0..=u32::MAX` or throws RangeError.
pub(super) fn to_index(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u32> {
    let number = to_num(vm, host, value)?;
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
pub(super) fn norm_rel(
    vm: &mut Vm,
    host: HostRef<'_>,
    value: Value,
    len: u32,
    default: u32,
) -> R<u32> {
    if value.is_undefined() {
        return Ok(default);
    }
    let number = to_num(vm, host, value)?;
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
pub(super) fn relative_index(
    vm: &mut Vm,
    host: HostRef<'_>,
    value: Value,
    len: u32,
) -> R<Option<u32>> {
    let number = to_num(vm, host, value)?;
    let trunc = if number.is_nan() { 0.0 } else { number.trunc() };
    let limit = f64::from(len);
    let index = if trunc < 0.0 { limit + trunc } else { trunc };
    if index < 0.0 || index >= limit {
        return Ok(None);
    }
    Ok(Some(index as u32))
}
/// Resolves the starting index for `indexOf`/`includes`.
pub(super) fn from_start(vm: &mut Vm, host: HostRef<'_>, value: Value, len: u32) -> R<u32> {
    if value.is_undefined() {
        return Ok(0);
    }
    norm_rel(vm, host, value, len, 0)
}
/// Resolves the starting index for `lastIndexOf`.
pub(super) fn from_end(vm: &mut Vm, host: HostRef<'_>, value: Value, len: u32) -> R<Option<u32>> {
    let number = to_num(vm, host, value)?;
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
fn bigint_element(kind: Kind, big: &BigInt) -> TypedElement {
    let raw = bigint_ops::as_uint_n(64, big)
        .map(|masked| masked.to_u64_digits().1.first().copied().unwrap_or(0))
        .unwrap_or(0);
    if kind == Kind::BigInt64 {
        TypedElement::BigInt(raw as i64)
    } else {
        TypedElement::BigUint(raw)
    }
}

/// Converts a JS value into a typed array element of `kind`.
pub(super) fn value_to_element(
    vm: &mut Vm,
    host: HostRef<'_>,
    kind: Kind,
    value: Value,
) -> R<TypedElement> {
    if kind.is_bigint() {
        let primitive = to_primitive(vm, host, value, false)?;
        if let Some(id) = primitive.as_bigint() {
            let big = vm.heap.bigint(id).ok_or_else(|| te("invalid BigInt"))?;
            return Ok(bigint_element(kind, big));
        }
        if primitive.is_bool() {
            let integer = if to_bool(vm, primitive) { 1 } else { 0 };
            let big = BigInt::from(integer);
            return Ok(bigint_element(kind, &big));
        }
        if let Some(id) = primitive.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(id);
            let big = bigint_ops::from_str_ecma(&text).ok_or_else(|| {
                JsError::new(ErrorKind::SyntaxError, "cannot convert string to BigInt")
            })?;
            return Ok(bigint_element(kind, &big));
        }
        return Err(te("cannot convert value to BigInt"));
    }
    Ok(TypedElement::Number(to_num(vm, host, value)?))
}

/// Converts a value with ECMAScript `ToLength` semantics into a `u64`.
pub(super) fn to_length(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u64> {
    let number = to_num(vm, host, value)?;
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    let max = 9_007_199_254_740_991.0f64;
    if number >= max {
        return Ok(9_007_199_254_740_991);
    }
    Ok(number.trunc() as u64)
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
    let mut data = buffer_mut(vm, parts.buf)?;
    for (offset, &element) in elements.iter().enumerate() {
        let index = start + offset as u32;
        if !ops::set_elem(&mut data, &parts.view, index, element)? {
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
        let mut data = buffer_mut(vm, buf)?;
        for (index, &element) in elements.iter().enumerate() {
            ops::set_elem(&mut data, &vd, index as u32, element)?;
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

use super::buffer::{dv_buffer, dv_byte_length, dv_byte_offset, dv_ctor, register_dv_methods};

macro_rules! value_getter {
    ($name:ident, |$vm:ident, $this:ident| $body:expr) => {
        pub(super) fn $name(v: &mut Vm, _: HostRef<'_>, t: Value, _: &[Value]) -> R<Value> {
            let $vm = v;
            let $this = t;
            $body
        }
    };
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
    set_prop(vm, host, proto_value, "constructor", ctor_value);
    lock_ctor_prototype(vm, ctor_value, proto);
    base64_hex::install(vm, host);
    proto
}

pub(super) fn ta_checked(vm: &Vm, this: Value) -> R<ViewParts> {
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    if data.detached {
        return Err(te("detached ArrayBuffer"));
    }
    if parts.oob {
        return Err(te("TypedArray view is out of bounds"));
    }
    ops::checked_view(data, &parts.view)?;
    Ok(parts)
}

pub(super) fn ta_checked_write(vm: &Vm, this: Value) -> R<ViewParts> {
    let parts = ta_checked(vm, this)?;
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    Ok(parts)
}

/// Length of a TypedArray receiver for ArrayIterator next; `None` for other values.
pub(crate) fn iteration_length(vm: &Vm, value: Value) -> R<Option<u64>> {
    let Some(id) = value.as_object() else {
        return Ok(None);
    };
    if vm.heap.kind_of(id) != ObjectKind::TypedArray {
        return Ok(None);
    }
    let header = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32) else {
        return Ok(None);
    };
    if view.kind == VIEW_KIND {
        return Ok(None);
    }
    Ok(Some(u64::from(ta_checked(vm, value)?.view.length)))
}

value_getter!(ta_buffer, |vm, this| {
    Ok(Value::from_object(resolve_ta(vm, this)?.buf))
});
fn ta_in_bounds(vm: &Vm, parts: &ViewParts) -> R<bool> {
    let data = buffer_ref(vm, parts.buf)?;
    Ok(!data.detached && !parts.oob)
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
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let Some(index) = relative_index(vm, host, arg(args, 0), parts.view.length)? else {
        return Ok(Value::UNDEFINED);
    };
    let current = resolve_ta(vm, this)?;
    if !ta_in_bounds(vm, &current)? || index >= current.view.length {
        return Ok(Value::UNDEFINED);
    }
    let data = buffer_ref(vm, current.buf)?;
    let element = ops::get_elem(data, &current.view, index)?
        .ok_or_else(|| te("TypedArray view is out of bounds"))?;
    element_to_value(vm, current.kind, element)
}

pub(super) fn ta_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let start = norm_rel(vm, host, arg(args, 0), len, 0)?;
    let end = norm_rel(vm, host, arg(args, 1), len, len)?.max(start);
    let count = end - start;
    let result = super::species_create(
        vm,
        host,
        this,
        parts.kind,
        &[Value::from_number(f64::from(count))],
        Some(count),
    )?;
    if count == 0 {
        return Ok(result);
    }
    let current = ta_checked(vm, this)?;
    let result_parts =
        resolve_ta(vm, result).map_err(|_| te("species constructor returned a non-TypedArray"))?;
    let size = current.kind.elem_size() as usize;
    if current.kind == result_parts.kind
        && current.view.length >= end
        && result_parts.view.length >= count
        && !buffer_ref(vm, current.buf)?.detached
        && !buffer_ref(vm, result_parts.buf)?.detached
    {
        let byte_len = count as usize * size;
        let src_start = current.view.byte_offset as usize + start as usize * size;
        let src_end = src_start + byte_len;
        let dst_start = result_parts.view.byte_offset as usize;
        let copies_forward =
            current.buf == result_parts.buf && src_start < dst_start && dst_start < src_end;
        if copies_forward {
            let mut data = buffer_mut(vm, result_parts.buf)?;
            if src_end <= data.bytes.len() && dst_start + byte_len <= data.bytes.len() {
                for index in 0..byte_len {
                    data.bytes[dst_start + index] = data.bytes[src_start + index];
                }
                return Ok(result);
            }
        } else {
            let bytes = buffer_ref(vm, current.buf)?
                .bytes
                .get(src_start..src_end)
                .map(<[u8]>::to_vec);
            if let Some(bytes) = bytes {
                let mut data = buffer_mut(vm, result_parts.buf)?;
                if dst_start + bytes.len() <= data.bytes.len() {
                    data.bytes[dst_start..dst_start + bytes.len()].copy_from_slice(&bytes);
                    return Ok(result);
                }
            }
        }
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(result);
        for offset in 0..count {
            let source_index = start + offset;
            if !super::has_iter_index(vm, this, source_index)? {
                continue;
            }
            let value = super::get_iter_value(vm, this, source_index)?;
            vm.root_temp(value);
            super::set_result_element(vm, host, result, offset, value)?;
        }
        Ok(result)
    })
}

pub(super) fn ta_fill(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    let len = parts.view.length;
    let element = value_to_element(vm, host, parts.kind, arg(args, 0))?;
    let start = norm_rel(vm, host, arg(args, 1), len, 0)?;
    let end = norm_rel(vm, host, arg(args, 2), len, len)?;
    ops::fill(
        &mut *buffer_mut(vm, parts.buf)?,
        &parts.view,
        start,
        end,
        element,
    )?;
    Ok(this)
}

pub(super) fn ta_reverse(
    vm: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    ops::reverse(&mut *buffer_mut(vm, parts.buf)?, &parts.view)?;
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
