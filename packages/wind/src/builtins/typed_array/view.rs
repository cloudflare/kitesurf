// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared TypedArray/DataView kernels, buffer metadata, and DataView builtins.

#[path = "base64_hex.rs"]
mod base64_hex;

use alloc::format;
use alloc::vec::Vec;

use crate::bigint::BigInt;

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::builtins::convert::to_primitive;
use crate::builtins::meta::{install_builtin_ctor, install_magic_getters, install_prop_table};
use crate::builtins::symbol::SYMBOL_SPECIES;
use crate::builtins::typed_array_ops::{self as ops, TypedArrayKind as Kind, TypedElement};
pub(super) use crate::builtins::typed_array_ops::{range_error as re, type_error as te};
use crate::builtins::{R, alloc_proto, arg, to_bool, to_num, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::{
    ArrayBufferData, FLAG_INLINE_TYPED, ObjHeader, ObjectKind, SlabClass, TypedArrayData,
};
use crate::host::HostHooks;
use crate::platform::math;
use crate::shape::DictObject;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_property};

/// `TypedArrayData::kind` sentinel stored by DataView instances.
pub(super) const VIEW_KIND: u8 = u8::MAX;
/// Packed high-payload kind nibble for plain zero-offset mutable local DataViews.
/// Sits above `TYPED_FLOAT64` (`8`) so `typed_get_fast` and `typed_set_fast` ignore it.
pub(crate) const FAST_DATA_VIEW: u32 = 0xF;
/// NativeFn payload tag prefix for the twelve TypedArray constructors.
pub(crate) const TAG_TA: u64 = 0x100;
/// NativeFn payload tag for the ArrayBuffer constructor.
pub(super) const TAG_AB: u64 = 0x201;
/// NativeFn payload tag for the SharedArrayBuffer constructor.
pub(super) const TAG_SAB: u64 = 0x202;
/// NativeFn payload tag for the DataView constructor.
pub(super) const TAG_DV: u64 = 0x203;

pub(crate) const AB_RESIZABLE: u16 = 1 << 8;
pub(crate) const AB_SHARED: u16 = 1 << 9;
pub(crate) const AB_GROWABLE: u16 = 1 << 10;
pub(crate) const VIEW_TRACKING: u16 = 1 << 11;
pub(crate) const VIEW_OOB: u16 = 1 << 12;
pub(super) const AB_IMMUTABLE: u16 = 1 << 13;

pub use super::external::*;
use super::bytes::{alloc_ta_from_bytes, copy_bytes, load_element};
pub(super) use super::external::{external_buffer_call, external_typed_call};
pub(crate) use super::external::{external_atomic_read, external_atomic_write, sync_view_buffer};

/// Resolved receiver metadata for a TypedArray prototype method.
pub(crate) struct ResolvedView {
    pub buf: ObjectId,
    pub view: TypedArrayData,
    pub kind: Kind,
    pub proto: Option<ObjectId>,
    pub oob: bool,
    pub tracking: bool,
}

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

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
pub(crate) fn buffer_is_shared(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.header(id).flags & AB_SHARED != 0
}
/// Returns true when `id` is an immutable ArrayBuffer object.
pub(crate) fn buffer_is_immutable(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.header(id).flags & AB_IMMUTABLE != 0
}
/// Borrows the backing data of an ArrayBuffer object.
pub(crate) fn buffer_ref(vm: &Vm, id: ObjectId) -> R<&ArrayBufferData> {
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
pub(crate) fn buffer_mut(
    vm: &mut Vm,
    id: ObjectId,
) -> R<impl core::ops::DerefMut<Target = ArrayBufferData> + '_> {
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
pub(super) fn alloc_buffer_header(
    vm: &mut Vm,
    raw: u32,
    max: u32,
    resizable: bool,
    shared: bool,
    growable: bool,
    proto: Option<ObjectId>,
) -> ObjectId {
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
    let raw = vm.heap.array_buffers.alloc_raw(ArrayBufferData::new(bytes));
    vm.heap.notice_buffers();
    alloc_buffer_header(vm, raw, max, resizable, shared, growable, proto)
}
/// Returns the byte length and detach state of an ArrayBuffer.
pub(super) fn buffer_state(vm: &Vm, id: ObjectId) -> R<(usize, bool)> {
    let data = buffer_ref(vm, id)?;
    Ok((buffer_byte_len(vm, id), data.is_detached()))
}
/// Allocates an immutable fixed-length ArrayBuffer from existing bytes.
#[inline(never)]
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
/// Allocates a zero-filled ArrayBuffer object via fallible zeroed allocation so fresh Wasm
/// pages skip redundant clearing while OOM still throws a JavaScript `RangeError`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn alloc_buffer(
    vm: &mut Vm,
    host: HostRef<'_>,
    len: u32,
    max: u32,
    resizable: bool,
    shared: bool,
    growable: bool,
    proto: Option<ObjectId>,
) -> R<ObjectId> {
    if len > crate::heap::data::MAX_ARRAY_BUFFER_BYTES {
        return Err(re("ArrayBuffer allocation failed"));
    }
    if (len as usize) >= crate::heap::data::LAZY_BUFFER_MIN {
        let raw = super::bytes::alloc_lazy_buffer_slot(vm, host, len, shared, proto)?;
        return Ok(alloc_buffer_header(
            vm, raw, max, resizable, shared, growable, proto,
        ));
    }
    if (len as usize) >= 128 * 1024 {
        vm.heap.ensure_room_below(len as usize);
    }
    let bytes = crate::heap::try_alloc_zeroed_bytes(len as usize)
        .ok_or_else(|| re("ArrayBuffer allocation failed"))?;
    debug_assert!(bytes.iter().all(|&byte| byte == 0));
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
/// Packs the arena slot in the low 32 bits and `(data << 4) | tag` in the high 32 bits for
/// fixed, mutable, zero-offset full-buffer local views so hot accesses need one bounds check.
pub(crate) fn pack_typed_payload(
    vm: &Vm,
    buf: ObjectId,
    raw: u32,
    byte_offset: u32,
    length: u32,
    kind: u8,
) -> u64 {
    let low = u64::from(raw);
    let (tag, expected_bytes) = if kind <= crate::realm::TYPED_FLOAT64 {
        let Some(elem_size) = Kind::from_code(kind).map(Kind::elem_size) else {
            return low;
        };
        (
            u32::from(kind),
            Some(u64::from(length) * u64::from(elem_size)),
        )
    } else if kind == VIEW_KIND {
        (FAST_DATA_VIEW, None)
    } else {
        return low;
    };
    let buf_header = vm.heap.header(buf);
    let data = buf_header.payload as u32;
    let blocked = if kind == VIEW_KIND {
        AB_RESIZABLE | AB_GROWABLE | AB_IMMUTABLE | AB_SHARED
    } else {
        AB_RESIZABLE | AB_GROWABLE | AB_IMMUTABLE
    };
    let plain = byte_offset == 0
        && data != 0
        && data < (1 << 28)
        && buf_header.flags & blocked == 0
        && (!vm.heap.external.has_host_objects() || vm.heap.external.buffer(data).is_none())
        && vm.heap.array_buffers.get_raw(data).is_some_and(|buffer| {
            !buffer.is_detached()
                && expected_bytes.is_none_or(|expected| buffer.len() as u64 == expected)
        });
    if !plain {
        return low;
    }
    let fast = (data << 4) | tag;
    low | (u64::from(fast) << 32)
}

pub(super) fn alloc_view_flags(
    vm: &mut Vm,
    buf: ObjectId,
    byte_offset: u32,
    length: u32,
    kind: u8,
    proto: Option<ObjectId>,
    extra_flags: u16,
) -> ObjectId {
    let data = vm.heap.header(buf).payload as u32;
    let raw = vm.heap.typed_arrays.alloc_raw(TypedArrayData {
        buffer: Some(buf),
        byte_offset,
        length,
        kind,
        data,
    });
    let mut header = ObjHeader::new(ObjectKind::TypedArray);
    header.proto = proto;
    header.payload = pack_typed_payload(vm, buf, raw, byte_offset, length, kind);
    header.aux_u32 = length;
    header.flags |= extra_flags;
    let view = vm.rooted_alloc_object(SlabClass::Class0, header);
    super::external::register_buffer_view(vm, buf, view);
    view
}
pub(crate) fn alloc_inline_typed(
    vm: &mut Vm,
    proto: ObjectId,
    code: u8,
    len: u32,
    byte_len: u32,
    words: Option<&[u64; 8]>,
) -> ObjectId {
    debug_assert!(
        code <= crate::realm::TYPED_FLOAT64 && byte_len <= crate::heap::INLINE_TYPED_MAX_BYTES
    );
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap
            .alloc_inline_typed_fast(proto, code, len, byte_len, words)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let class = SlabClass::from_u8(byte_len.div_ceil(16) as u8).unwrap_or(SlabClass::Class4);
        let mut header = ObjHeader::new(ObjectKind::TypedArray);
        header.proto = Some(proto);
        header.flags = crate::heap::FLAG_EXTENSIBLE | FLAG_INLINE_TYPED;
        header.aux_u32 = len | (u32::from(code) << 8);
        let id = vm.rooted_alloc_object(class, header);
        vm.heap.finish_inline_typed_cell(id, byte_len, words);
        id
    }
}

#[cold]
#[inline(never)]
pub(crate) fn materialize_inline_typed(vm: &mut Vm, id: ObjectId) -> R<()> {
    let Some((code, len)) = vm.heap.inline_typed_meta(id) else {
        return Ok(());
    };
    let kind = Kind::from_code(code).ok_or_else(|| te("TypedArray method receiver is invalid"))?;
    let byte_len = len
        .checked_mul(kind.elem_size())
        .ok_or_else(|| re("byte length is out of bounds"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len as usize)
        .map_err(|_| re("ArrayBuffer allocation failed"))?;
    bytes.resize(byte_len as usize, 0);
    vm.heap.inline_typed_read_bytes(id, &mut bytes);
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        let ab_proto = vm.intrinsics.array_buffer_proto;
        let buf = alloc_buffer_parts(vm, bytes, byte_len, false, false, false, ab_proto);
        vm.root_temp(Value::from_object(buf));
        let data = vm.heap.header(buf).payload as u32;
        let view_raw = vm.heap.typed_arrays.alloc_raw(TypedArrayData {
            buffer: Some(buf),
            byte_offset: 0,
            length: len,
            kind: code,
            data,
        });
        let mut header = vm.heap.header(id);
        header.flags &= !FLAG_INLINE_TYPED;
        header.aux_u32 = len;
        header.payload = pack_typed_payload(vm, buf, view_raw, 0, len, code);
        vm.heap.set_header(id, &header);
        super::external::register_buffer_view(vm, buf, id);
        Ok(())
    })
}

pub fn ensure_view_buffer(vm: &mut Vm, id: ObjectId) -> bool {
    materialize_inline_typed(vm, id).is_ok()
}

/// Allocates a length-tracking TypedArray view over a resizable buffer.
#[cfg(test)]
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
    super::external::sync_buffer_views(vm, buf);
}
/// Creates a prototype object whose properties live in dictionary storage.
#[inline(never)]
pub(super) fn dict_proto(vm: &mut Vm, parent: Option<ObjectId>) -> ObjectId {
    let id = alloc_proto(vm, parent);
    let raw = vm.heap.alloc_dict(DictObject::new()).0.get();
    let mut header = vm.heap.header(id);
    header.shape = ShapeId::DICT;
    header.aux = raw;
    vm.heap.set_header(id, &header);
    id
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
pub(super) fn ctor_proto(vm: &mut Vm, host: HostRef<'_>, ctor: ObjectId) -> R<ObjectId> {
    let atom = crate::atom::Atom::PROTOTYPE;
    if let Some(own) = crate::vm::fast_prototype(vm, ctor, atom) {
        return own.ok_or(te("bad constructor prototype"));
    }
    let value = get_property(vm, host, Value::from_object(ctor), atom)?;
    value.as_object().ok_or(te("bad constructor prototype"))
}
fn raw_view(vm: &Vm, this: Value) -> Option<(TypedArrayData, Option<ObjectId>, u16)> {
    let id = this
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::TypedArray)?;
    let header = vm.heap.header(id);
    let view = vm
        .heap
        .typed_arrays
        .get_raw(header.payload as u32)
        .copied()?;
    Some((view, header.proto, header.flags))
}

fn typed_parts(vm: &Vm, this: Value) -> R<(TypedArrayData, Option<ObjectId>, u16)> {
    raw_view(vm, this).ok_or_else(|| te("TypedArray method receiver is invalid"))
}
/// Resolves a TypedArray receiver for prototype methods.
pub(super) fn resolve_ta_borrowed(vm: &Vm, this: Value) -> R<ResolvedView> {
    let bad = || te("TypedArray method receiver is invalid");
    let (view, proto, flags) = typed_parts(vm, this)?;
    let kind = Kind::from_code(view.kind).ok_or_else(bad)?;
    let buf = view.buffer.ok_or_else(bad)?;
    Ok(ResolvedView {
        buf,
        view,
        kind,
        proto,
        oob: flags & VIEW_OOB != 0,
        tracking: flags & VIEW_TRACKING != 0,
    })
}

pub(crate) fn resolve_ta(vm: &mut Vm, this: Value) -> R<ResolvedView> {
    let bad = || te("TypedArray method receiver is invalid");
    let id = this.as_object().ok_or_else(bad)?;
    let mut header = vm.heap.header(id);
    if header.kind != ObjectKind::TypedArray {
        return Err(bad());
    }
    if header.flags & FLAG_INLINE_TYPED != 0 {
        materialize_inline_typed(vm, id)?;
        header = vm.heap.header(id);
    }
    let view = vm
        .heap
        .typed_arrays
        .get_raw(header.payload as u32)
        .copied()
        .ok_or_else(bad)?;
    let kind = Kind::from_code(view.kind).ok_or_else(bad)?;
    let buf = view.buffer.ok_or_else(bad)?;
    Ok(ResolvedView {
        buf,
        view,
        kind,
        proto: header.proto,
        oob: header.flags & VIEW_OOB != 0,
        tracking: header.flags & VIEW_TRACKING != 0,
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
    host: HostRef<'_>,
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
#[inline(never)]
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

#[inline]
pub(super) fn resolve_dv(vm: &Vm, this: Value) -> R<(ObjectId, TypedArrayData, bool)> {
    let bad = || te("DataView method receiver is invalid");
    let (view, _, flags) = raw_view(vm, this).ok_or_else(bad)?;
    if view.kind != VIEW_KIND {
        return Err(bad());
    }
    let buf = view.buffer.ok_or_else(|| te("invalid DataView"))?;
    Ok((buf, view, flags & VIEW_TRACKING != 0))
}
/// Checks a DataView's backing buffer and returns its current bounds.
#[inline(never)]
pub(super) fn dv_bounds(
    vm: &Vm,
    buf: ObjectId,
    mut view: TypedArrayData,
    tracking: bool,
) -> R<TypedArrayData> {
    let data = buffer_ref(vm, buf)?;
    if data.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    let total = if vm.heap.external.has_host_objects() {
        buffer_byte_len(vm, buf)
    } else {
        data.len()
    };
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
/// Resolves the constructor used by a species-creating builtin.
#[inline(never)]
pub(super) fn species_constructor(
    vm: &mut Vm,
    host: HostRef<'_>,
    target: Value,
    default: Value,
    is_constructor: fn(&mut Vm, Value) -> R<bool>,
) -> R<Value> {
    let ctor = get_property(vm, host, target, crate::atom::Atom::CONSTRUCTOR)?;
    if ctor.is_undefined() {
        return Ok(default);
    }
    if !ctor.is_object() {
        return Err(te("constructor is not an object"));
    }
    let species = get_property(vm, host, ctor, Atom::from_symbol(SYMBOL_SPECIES))?;
    if species.is_nullish() {
        return Ok(default);
    }
    if !is_constructor(vm, species)? {
        return Err(te("species constructor is not a constructor"));
    }
    Ok(species)
}
/// Truncates a numeric conversion, mapping `NaN` to zero.
#[inline(never)]
pub(super) fn to_trunc(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<f64> {
    let number = to_num(vm, host, value)?;
    Ok(if number.is_nan() {
        0.0
    } else {
        math::trunc(number)
    })
}
/// Truncates a numeric conversion and rejects values outside `0..=max`.
#[inline(never)]
pub(super) fn bounded_trunc(
    vm: &mut Vm,
    host: HostRef<'_>,
    value: Value,
    max: f64,
    message: &str,
) -> R<f64> {
    let trunc = to_trunc(vm, host, value)?;
    if trunc < 0.0 || trunc > max {
        return Err(re(message));
    }
    Ok(trunc)
}
/// Builds V8's invalid typed array length error.
#[inline(never)]
pub(super) fn invalid_ta_length(vm: &Vm, value: Value) -> JsError {
    re(&format!(
        "Invalid typed array length: {}",
        crate::builtins::describe::value_text(vm, value)
    ))
}
/// Converts a value to a JS integer index in `0..=u32::MAX` or throws RangeError.
pub(super) fn to_index(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u32> {
    let max = f64::from(u32::MAX);
    Ok(bounded_trunc(vm, host, value, max, "invalid integer index")? as u32)
}
/// Converts a TypedArray constructor length argument, reporting V8's message on failure.
#[inline(never)]
pub(super) fn to_typed_array_length(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u32> {
    if let Some(length) = value.as_i32()
        && length >= 0
    {
        return Ok(length as u32);
    }
    let trunc = to_trunc(vm, host, value)?;
    if trunc < 0.0 || trunc > f64::from(u32::MAX) {
        return Err(invalid_ta_length(vm, value));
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
    let trunc = to_trunc(vm, host, value)?;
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
    let trunc = to_trunc(vm, host, value)?;
    let limit = f64::from(len);
    let index = if trunc < 0.0 { limit + trunc } else { trunc };
    if index < 0.0 || index >= limit {
        return Ok(None);
    }
    Ok(Some(index as u32))
}
/// Resolves the starting index for `lastIndexOf`.
pub(super) fn from_end(vm: &mut Vm, host: HostRef<'_>, value: Value, len: u32) -> R<Option<u32>> {
    let trunc = to_trunc(vm, host, value)?;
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
/// Returns the low 64 bits of a BigInt as an unsigned value.
#[inline(never)]
pub(crate) fn bigint_low_bits(big: &BigInt) -> u64 {
    bigint_ops::as_uint_n(64, big)
        .map(|masked| masked.to_u64_digits().1.first().copied().unwrap_or(0))
        .unwrap_or(0)
}
fn bigint_element(kind: Kind, big: &BigInt) -> TypedElement {
    let raw = bigint_low_bits(big);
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
            let big = bigint_ops::from_str_ecma_checked(vm, &text)?.ok_or_else(|| {
                JsError::new(ErrorKind::SyntaxError, "cannot convert string to BigInt")
            })?;
            return Ok(bigint_element(kind, &big));
        }
        return Err(te("cannot convert value to BigInt"));
    }
    if let Some(number) = value.as_f64() {
        return Ok(TypedElement::Number(number));
    }
    Ok(TypedElement::Number(to_num(vm, host, value)?))
}

/// Converts a value with ECMAScript `ToLength` semantics into a `u64`.
#[inline(never)]
pub(super) fn to_length(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u64> {
    let number = to_num(vm, host, value)?;
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    let max = 9_007_199_254_740_991.0f64;
    if number >= max {
        return Ok(9_007_199_254_740_991);
    }
    Ok(math::trunc(number) as u64)
}
/// Converts one typed array element back into a JS value.
pub(crate) fn element_to_value(vm: &mut Vm, kind: Kind, element: TypedElement) -> R<Value> {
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
/// Reserves room for `len` entries, reporting the ArrayBuffer RangeError on failure.
pub(super) fn reserved_vec<T>(len: usize) -> R<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| re("ArrayBuffer allocation failed"))?;
    Ok(out)
}
/// Copies a range of elements out of a typed array.
pub(super) fn ta_elems(
    vm: &Vm,
    parts: &ResolvedView,
    start: u32,
    count: u32,
) -> R<Vec<TypedElement>> {
    let data = buffer_ref(vm, parts.buf)?;
    let mut out = reserved_vec(count as usize)?;
    for index in start..start + count {
        let element = ops::get_elem(data, &parts.view, index)?
            .ok_or_else(|| te("TypedArray view is out of bounds"))?;
        out.push(element);
    }
    Ok(out)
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
        .ok_or_else(|| re("TypedArray length too large"))? as usize;
    let size = kind.elem_size() as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| re("ArrayBuffer allocation failed"))?;
    bytes.resize(byte_len, 0);
    for (element, chunk) in elements.iter().zip(bytes.chunks_exact_mut(size)) {
        ops::write_le(chunk, ops::element_to_bits(kind, *element)?);
    }
    super::bytes::alloc_ta_from_bytes(vm, kind, proto, bytes)
}
/// Reads all elements of a typed array as rooted JS values.
pub(super) fn read_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parts: &ResolvedView,
) -> R<Vec<Value>> {
    let mut values = reserved_vec(parts.view.length as usize)?;
    if external_buffer_handle(vm, parts.buf).is_some() {
        for index in 0..parts.view.length {
            let element = load_element(vm, host, parts, index)?;
            let value = element_to_value(vm, parts.kind, element)?;
            vm.root_temp(value);
            values.push(value);
        }
        return Ok(values);
    }
    let elems = ta_elems(vm, parts, 0, parts.view.length)?;
    for element in elems {
        let value = element_to_value(vm, parts.kind, element)?;
        vm.root_temp(value);
        values.push(value);
    }
    Ok(values)
}

use super::buffer::{dv_buffer, dv_ctor, dv_field, register_dv_methods};

/// Installs the DataView prototype, methods, and constructor.
#[inline(never)]
#[optimize(size)]
pub(super) fn install_data_view(
    vm: &mut Vm,
    host: HostRef<'_>,
    object_proto: Option<ObjectId>,
) -> ObjectId {
    let proto = dict_proto(vm, object_proto);
    let proto_value = Value::from_object(proto);
    install_prop_table(vm, host, proto_value, &[], &[("buffer", dv_buffer)]);
    install_magic_getters(vm, proto, dv_field, &[("byteLength", 0), ("byteOffset", 1)]);
    register_dv_methods(vm, host, proto_value);
    let _ = install_builtin_ctor(vm, host, "DataView", dv_ctor, proto, Some(TAG_DV), false);
    base64_hex::install(vm, host);
    proto
}

pub(super) fn ta_checked(vm: &mut Vm, this: Value) -> R<ResolvedView> {
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    if data.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    if parts.oob {
        return Err(te("TypedArray view is out of bounds"));
    }
    if external_buffer_handle(vm, parts.buf).is_none() {
        ops::view_byte_length(parts.kind, &parts.view, data.len())?;
    }
    Ok(parts)
}

pub(super) fn ta_checked_write(vm: &mut Vm, this: Value) -> R<ResolvedView> {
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
    if let Some((_, len)) = vm.heap.inline_typed_meta(id) {
        return Ok(Some(u64::from(len)));
    }
    let header = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32) else {
        return Ok(None);
    };
    if view.kind == VIEW_KIND {
        return Ok(None);
    }
    let parts = resolve_ta_borrowed(vm, value)?;
    let data = buffer_ref(vm, parts.buf)?;
    if data.is_detached() {
        return Err(te("detached ArrayBuffer"));
    }
    if parts.oob {
        return Err(te("TypedArray view is out of bounds"));
    }
    if external_buffer_handle(vm, parts.buf).is_none() {
        ops::view_byte_length(parts.kind, &parts.view, data.len())?;
    }
    Ok(Some(u64::from(parts.view.length)))
}

pub(super) fn ta_buffer(vm: &mut Vm, _: HostRef<'_>, this: Value, _: &[Value]) -> R<Value> {
    Ok(Value::from_object(resolve_ta(vm, this)?.buf))
}

/// Reads a TypedArray field by magic tag: 0 length, 1 byteLength, 2 byteOffset.
pub(super) fn ta_field_getter(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    _: &[Value],
    magic: u16,
) -> R<Value> {
    if let Some(id) = this.as_object()
        && let Some((code, len)) = vm.heap.inline_typed_meta(id)
    {
        let value = match magic {
            0 => len,
            1 => Kind::from_code(code).map_or(0, |kind| len.saturating_mul(kind.elem_size())),
            _ => 0,
        };
        return Ok(Value::from_number(f64::from(value)));
    }
    let parts = resolve_ta(vm, this)?;
    sync_external_buffer(vm, host, parts.buf);
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    let value = if !data.is_detached() && !parts.oob {
        match magic {
            0 => parts.view.length,
            1 => parts.view.length.saturating_mul(parts.kind.elem_size()),
            _ => parts.view.byte_offset,
        }
    } else {
        0
    };
    Ok(Value::from_number(f64::from(value)))
}

pub(super) fn ta_at(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let Some(index) = relative_index(vm, host, arg(args, 0), parts.view.length)? else {
        return Ok(Value::UNDEFINED);
    };
    super::get_iter_value(vm, host, this, index)
}

fn try_slice_inline(
    vm: &mut Vm,
    this: Value,
    result: Value,
    start: u32,
    end: u32,
    count: u32,
) -> R<Option<Value>> {
    let Some(result_id) = result.as_object() else {
        return Ok(None);
    };
    let Some((dst_code, dst_len)) = vm.heap.inline_typed_meta(result_id) else {
        return Ok(None);
    };
    if dst_len < count {
        return Ok(None);
    }
    let Some(dst_kind) = Kind::from_code(dst_code) else {
        return Ok(None);
    };
    let size = dst_kind.elem_size() as usize;
    let byte_len = count as usize * size;
    if byte_len > 64 {
        return Ok(None);
    }
    if let Some(src_id) = this.as_object()
        && let Some((src_code, src_len)) = vm.heap.inline_typed_meta(src_id)
    {
        if src_code != dst_code || src_len < end {
            return Ok(None);
        }
        let mut buf = [0u8; 64];
        vm.heap
            .inline_typed_read_bytes(src_id, &mut buf[..src_len as usize * size]);
        let src_start = start as usize * size;
        vm.heap
            .inline_typed_write_bytes(result_id, 0, &buf[src_start..src_start + byte_len]);
        return Ok(Some(result));
    }
    let current = ta_checked(vm, this)?;
    if current.kind.code() != dst_code
        || current.view.length < end
        || external_buffer_handle(vm, current.buf).is_some()
    {
        return Ok(None);
    }
    let mut buf = [0u8; 64];
    {
        let data = buffer_ref(vm, current.buf)?;
        if data.is_detached() || !data.is_local() {
            return Ok(None);
        }
        let src_start = current.view.byte_offset as usize + start as usize * size;
        let Some(committed) = data.committed() else {
            return Ok(None);
        };
        if src_start < committed.len() {
            let copy_len = (committed.len() - src_start).min(byte_len);
            buf[..copy_len].copy_from_slice(&committed[src_start..src_start + copy_len]);
        }
    }
    vm.heap
        .inline_typed_write_bytes(result_id, 0, &buf[..byte_len]);
    Ok(Some(result))
}

pub(super) fn ta_slice(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let (kind, len) = if let Some(id) = this.as_object()
        && let Some((code, len)) = vm.heap.inline_typed_meta(id)
    {
        let kind =
            Kind::from_code(code).ok_or_else(|| te("TypedArray method receiver is invalid"))?;
        (kind, len)
    } else {
        let parts = ta_checked(vm, this)?;
        (parts.kind, parts.view.length)
    };
    let start = norm_rel(vm, host, arg(args, 0), len, 0)?;
    let end = norm_rel(vm, host, arg(args, 1), len, len)?.max(start);
    let count = end - start;
    let result = super::species_create(
        vm,
        host,
        this,
        kind,
        &[Value::from_number(f64::from(count))],
        Some(count),
    )?;
    if count == 0 {
        return Ok(result);
    }
    if let Some(done) = try_slice_inline(vm, this, result, start, end, count)? {
        return Ok(done);
    }
    let current = ta_checked(vm, this)?;
    let result_parts =
        resolve_ta(vm, result).map_err(|_| te("species constructor returned a non-TypedArray"))?;
    let size = current.kind.elem_size() as usize;
    if current.kind == result_parts.kind
        && current.view.length >= end
        && result_parts.view.length >= count
        && !buffer_ref(vm, current.buf)?.is_detached()
        && !buffer_ref(vm, result_parts.buf)?.is_detached()
    {
        let byte_len = count as usize * size;
        let src_start = current.view.byte_offset as usize + start as usize * size;
        let src_end = src_start + byte_len;
        let dst_start = result_parts.view.byte_offset as usize;
        let copies_forward =
            current.buf == result_parts.buf && src_start < dst_start && dst_start < src_end;
        if copies_forward {
            let mut data = buffer_mut(vm, result_parts.buf)?;
            if let Some(bytes) = data.committed_mut()
                && src_end <= bytes.len()
                && dst_start + byte_len <= bytes.len()
            {
                for index in 0..byte_len {
                    bytes[dst_start + index] = bytes[src_start + index];
                }
                return Ok(result);
            }
        } else {
            super::bytes::copy_between(
                vm,
                host,
                current.buf,
                src_start,
                result_parts.buf,
                dst_start,
                byte_len,
            )?;
            return Ok(result);
        }
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(result);
        for offset in 0..count {
            let source_index = start + offset;
            let Some(value) = super::get_iter_element(vm, host, this, source_index)? else {
                continue;
            };
            vm.root_temp(value);
            super::set_result_element(vm, host, result, offset, value)?;
        }
        Ok(result)
    })
}

fn finish_heap_fill(
    vm: &mut Vm,
    this: Value,
    current: ResolvedView,
    element: TypedElement,
    start: u32,
    end: u32,
) -> R<Value> {
    if start >= end {
        return Ok(this);
    }
    vm.charge_work(u64::from(end - start))?;
    let (kind, offset) = {
        let data = buffer_ref(vm, current.buf)?;
        let (kind, offset, _) = ops::checked_view(data, &current.view)?;
        (kind, offset)
    };
    let raw = ops::element_to_bits(kind, element)?;
    if raw != 0 {
        let byte_end = offset + end as usize * kind.elem_size() as usize;
        let slot = vm.heap.header(current.buf).payload as u32;
        if !vm.heap.commit_array_buffer(slot, byte_end) {
            return Err(re("ArrayBuffer allocation failed"));
        }
    }
    let mut data = buffer_mut(vm, current.buf)?;
    ops::fill(&mut data, &current.view, start, end, element)?;
    Ok(this)
}

pub(super) fn ta_fill(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let value_arg = arg(args, 0);
    let start_arg = arg(args, 1);
    let end_arg = arg(args, 2);
    if let Some(id) = this.as_object()
        && let Some((code, len)) = vm.heap.inline_typed_meta(id)
    {
        let kind =
            Kind::from_code(code).ok_or_else(|| te("TypedArray method receiver is invalid"))?;
        let element = value_to_element(vm, host, kind, value_arg)?;
        let start = norm_rel(vm, host, start_arg, len, 0)?;
        let end = norm_rel(vm, host, end_arg, len, len)?;
        if vm.heap.is_inline_typed(id) {
            let end = end.min(len);
            if start >= end {
                return Ok(this);
            }
            vm.charge_work(u64::from(end - start))?;
            let raw = ops::element_to_bits(kind, element)?;
            let size = kind.elem_size() as usize;
            let mut elem_bytes = [0u8; 8];
            ops::write_le(&mut elem_bytes[..size], raw);
            let byte_len = (end - start) as usize * size;
            let mut fill_buf = [0u8; 64];
            for chunk in fill_buf[..byte_len].chunks_exact_mut(size) {
                chunk.copy_from_slice(&elem_bytes[..size]);
            }
            vm.heap
                .inline_typed_write_bytes(id, start as usize * size, &fill_buf[..byte_len]);
            return Ok(this);
        }
        let current = ta_checked_write(vm, this)?;
        let end = end.min(current.view.length);
        return finish_heap_fill(vm, this, current, element, start, end);
    }
    let parts = ta_checked_write(vm, this)?;
    let len = parts.view.length;
    let may_run_code = value_arg.is_object() || start_arg.is_object() || end_arg.is_object();
    let element = value_to_element(vm, host, parts.kind, value_arg)?;
    let start = norm_rel(vm, host, start_arg, len, 0)?;
    let end = norm_rel(vm, host, end_arg, len, len)?;
    let (current, end) = if may_run_code {
        let current = ta_checked_write(vm, this)?;
        let end = end.min(current.view.length);
        (current, end)
    } else {
        (parts, end.min(len))
    };
    finish_heap_fill(vm, this, current, element, start, end)
}

pub(super) fn ta_reverse(vm: &mut Vm, _: HostRef<'_>, this: Value, _: &[Value]) -> R<Value> {
    let parts = ta_checked_write(vm, this)?;
    vm.charge_work(u64::from(parts.view.length))?;
    let offset = parts.view.byte_offset as usize;
    let committed = buffer_ref(vm, parts.buf)?.committed_len();
    if parts.view.length >= 2 && offset < committed {
        let byte_end = offset + parts.view.length as usize * parts.kind.elem_size() as usize;
        let slot = vm.heap.header(parts.buf).payload as u32;
        if !vm.heap.commit_array_buffer(slot, byte_end) {
            return Err(re("ArrayBuffer allocation failed"));
        }
    }
    ops::reverse(&mut *buffer_mut(vm, parts.buf)?, &parts.view)?;
    Ok(this)
}

/// Copies a view's element bytes out of its buffer.
pub(super) fn copy_view_bytes(vm: &mut Vm, host: HostRef<'_>, parts: &ResolvedView) -> R<Vec<u8>> {
    let size = parts.kind.elem_size() as usize;
    let len = (parts.view.length as usize)
        .checked_mul(size)
        .ok_or_else(|| re("TypedArray length too large"))?;
    copy_bytes(vm, host, parts.buf, parts.view.byte_offset as usize, len)
}

pub(super) fn ta_reversed(vm: &mut Vm, host: HostRef<'_>, this: Value, _: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let size = parts.kind.elem_size() as usize;
    let mut bytes = copy_view_bytes(vm, host, &parts)?;
    ops::reverse_span(&mut bytes, size);
    let proto = typed_array_proto_for_kind(vm, host, parts.kind);
    alloc_ta_from_bytes(vm, parts.kind, proto, bytes)
}
