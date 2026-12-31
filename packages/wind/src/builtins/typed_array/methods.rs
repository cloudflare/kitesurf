// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! TypedArray constructors, conversions, and prototype method implementations.

use core::cmp::Ordering;
use alloc::borrow::ToOwned;
use alloc::vec::Vec;
use smallvec::SmallVec;

pub(super) use super::construct::{make_typed_array, make_typed_array_proto};

use super::bytes::{alloc_ta_from_bytes, copy_view_as, load_element, store_bytes, store_element};
use super::construct::{NumericArrayBytes, encode_plain_numeric_array};
use super::view::{
    ResolvedView, TAG_TA, alloc_inline_typed, alloc_ta_filled, alloc_view_flags,
    buffer_is_immutable, buffer_meta, buffer_mut, buffer_ref, copy_view_bytes, element_to_value,
    external_buffer_handle, from_end, invalid_ta_length, norm_rel, re, read_values, reserved_vec,
    resolve_ta, resolve_ta_borrowed, species_constructor, sync_external_buffer, sync_view_buffer,
    ta_checked, ta_checked_write, te, to_length, to_trunc, typed_array_proto_for_kind,
    value_to_element,
};
use super::callback_this;
use crate::atom::Atom;
use crate::builtins::object::b;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::builtins::typed_array_ops::{self, TypedArrayKind as Kind, TypedElement};
use crate::builtins::{R, arg, array_len, number_ops, to_bool, to_str, to_text, with_roots};
use crate::string::{Text, TextBuilder};
use crate::builtins::to_num;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{
    ELEMENT_ACCESS_WORK, Vm, construct_value_inner, get_element, get_property, value_is_constructor,
};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

pub(super) use crate::builtins::object::is_callable;

fn length_from_value(vm: &mut Vm, host: HostRef<'_>, value: Value) -> R<u32> {
    let length = to_length(vm, host, value)?;
    u32::try_from(length).map_err(|_| invalid_ta_length(vm, value))
}

pub(super) fn source_length(vm: &mut Vm, host: HostRef<'_>, source: Value) -> R<u32> {
    let Some(id) = source.as_object() else {
        return Err(te("source is not an object"));
    };
    if vm.heap.kind_of(id) == ObjectKind::Array {
        return Ok(array_len(vm, id));
    }
    let value = get_property(vm, host, source, Atom::LENGTH)?;
    length_from_value(vm, host, value)
}

pub(super) fn collect_source(
    vm: &mut Vm,
    host: HostRef<'_>,
    source: Value,
    kind: Kind,
    len: u32,
) -> R<Vec<TypedElement>> {
    let mut out = reserved_vec(len as usize)?;
    for index in 0..len {
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        let key = Value::from_number(f64::from(index));
        let value = get_element(vm, host, source, key)?;
        out.push(value_to_element(vm, host, kind, value)?);
    }
    Ok(out)
}

pub(super) fn collect_iterable_values(
    vm: &mut Vm,
    host: HostRef<'_>,
    source: Value,
    method: Value,
) -> R<SmallVec<[Value; 8]>> {
    with_roots(vm, |vm| {
        vm.root_temp(source);
        vm.root_temp(method);
        let iterator = vm.call_value(method, source, &[], host)?;
        if !iterator.is_object() {
            return Err(te("iterator is not an object"));
        }
        vm.root_temp(iterator);
        let next_atom = crate::atom::Atom::NEXT;
        let next = get_property(vm, host, iterator, next_atom)?;
        if !is_callable(vm, next) {
            return Err(te("iterator next is not a function"));
        }
        vm.root_temp(next);
        let done_atom = crate::atom::Atom::DONE;
        let value_atom = crate::atom::Atom::VALUE;
        let mut values: SmallVec<[Value; 8]> = SmallVec::new();
        loop {
            vm.charge_work(ELEMENT_ACCESS_WORK)?;
            let step = vm.call_value(next, iterator, &[], host)?;
            if !step.is_object() {
                return Err(te("iterator result is not an object"));
            }
            vm.root_temp(step);
            let done = get_property(vm, host, step, done_atom)?;
            if to_bool(vm, done) {
                break;
            }
            let value = get_property(vm, host, step, value_atom)?;
            vm.root_temp(value);
            values.push(value);
        }
        Ok(values)
    })
}

#[inline(never)]
fn default_ta_ctor(vm: &mut Vm, kind: Kind) -> R<Value> {
    let Some(value) =
        vm.intrinsics.typed_array_ctors[usize::from(kind.code())].map(Value::from_object)
    else {
        return Err(te("missing TypedArray constructor"));
    };
    if !value_is_constructor(vm, value)? {
        return Err(te("missing TypedArray constructor"));
    }
    Ok(value)
}

#[inline(never)]
pub(super) fn species_create(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    kind: Kind,
    args: &[Value],
    min_len: Option<u32>,
) -> R<Value> {
    let default = default_ta_ctor(vm, kind)?;
    let ctor = species_constructor(vm, host, this, default, value_is_constructor)?;
    let result = construct_value_inner(vm, host, ctor, args)?;
    if let Some(res_id) = result.as_object()
        && let Some((res_code, res_len)) = vm.heap.inline_typed_meta(res_id)
    {
        let res_kind = Kind::from_code(res_code)
            .ok_or_else(|| te("species constructor returned a non-TypedArray"))?;
        if res_kind.is_bigint() != kind.is_bigint() {
            return Err(te("mismatched TypedArray content type"));
        }
        if let Some(min_len) = min_len
            && res_len < min_len
        {
            return Err(te("species result length is too small"));
        }
        return Ok(result);
    }
    let parts =
        resolve_ta(vm, result).map_err(|_| te("species constructor returned a non-TypedArray"))?;
    if parts.kind.is_bigint() != kind.is_bigint() {
        return Err(te("mismatched TypedArray content type"));
    }
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    if let Some(min_len) = min_len {
        let attached = !buffer_ref(vm, parts.buf)?.is_detached() && !parts.oob;
        if !attached || parts.view.length < min_len {
            return Err(te("species result length is too small"));
        }
    }
    Ok(result)
}

#[optimize(size)]
pub(super) fn get_iter_element(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    index: u32,
) -> R<Option<Value>> {
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    if data.is_detached() || parts.oob || index >= parts.view.length {
        return Ok(None);
    }
    let element = if external_buffer_handle(vm, parts.buf).is_some() {
        load_element(vm, host, &parts, index)?
    } else {
        match typed_array_ops::get_elem(data, &parts.view, index)? {
            Some(element) => element,
            None => return Ok(None),
        }
    };
    Ok(Some(element_to_value(vm, parts.kind, element)?))
}

pub(super) fn get_iter_value(vm: &mut Vm, host: HostRef<'_>, this: Value, index: u32) -> R<Value> {
    Ok(get_iter_element(vm, host, this, index)?.unwrap_or(Value::UNDEFINED))
}

/// Stores `element` when `this` is still an attached, in-bounds view.
#[optimize(size)]
fn store_attached(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    index: u32,
    element: TypedElement,
) -> R<()> {
    let Ok(parts) = resolve_ta(vm, this) else {
        return Ok(());
    };
    let data = buffer_ref(vm, parts.buf)?;
    if data.is_detached() || parts.oob || index >= parts.view.length {
        return Ok(());
    }
    store_element(vm, host, &parts, index, element)
}

pub(super) fn set_result_element(
    vm: &mut Vm,
    host: HostRef<'_>,
    result: Value,
    index: u32,
    value: Value,
) -> R<()> {
    let Ok(parts) = resolve_ta(vm, result) else {
        return Ok(());
    };
    let element = value_to_element(vm, host, parts.kind, value)?;
    store_attached(vm, host, result, index, element)
}

fn super_ta_proto(vm: &mut Vm, host: HostRef<'_>, this: Value, kind: Kind) -> Option<ObjectId> {
    let default = default_ta_ctor(vm, kind).ok()?;
    let atom = crate::atom::Atom::PROTOTYPE;
    let base = get_property(vm, host, default, atom).ok()?.as_object()?;
    super::view::super_proto_for(vm, this, base)
}

pub(super) fn ta_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if let Some(id) = this.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::NativeFn
            && let Some(code) = header.payload.checked_sub(TAG_TA)
            && let Ok(code) = u8::try_from(code)
            && let Some(kind) = Kind::from_code(code)
        {
            return make_typed_array(vm, host, args, kind, id);
        }
    }
    for meta in &typed_array_ops::KIND_TABLE {
        if let Some(proto) = super_ta_proto(vm, host, this, meta.kind) {
            return make_typed_array_proto(vm, host, args, meta.kind, proto);
        }
    }
    Err(te("constructor requires new"))
}

fn construct_from_ctor(vm: &mut Vm, host: HostRef<'_>, ctor: Value, len: u32) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        let len_value = Value::from_number(f64::from(len));
        let result = construct_value_inner(vm, host, ctor, &[len_value])?;
        vm.root_temp(result);
        if let Some(res_id) = result.as_object()
            && let Some((_, res_len)) = vm.heap.inline_typed_meta(res_id)
        {
            if res_len < len {
                return Err(te("TypedArray result length is too small"));
            }
            return Ok(result);
        }
        let parts =
            resolve_ta(vm, result).map_err(|_| te("constructor did not return a TypedArray"))?;
        if buffer_is_immutable(vm, parts.buf) {
            return Err(te("immutable ArrayBuffer"));
        }
        let attached = !buffer_ref(vm, parts.buf)?.is_detached() && !parts.oob;
        if !attached || parts.view.length < len {
            return Err(te("TypedArray result length is too small"));
        }
        Ok(result)
    })
}

pub(super) fn ta_from(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    if !value_is_constructor(vm, this)? {
        return Err(te("TypedArray.from receiver is not a constructor"));
    }
    let source = arg(args, 0);
    let mapper = arg(args, 1);
    let has_map = !mapper.is_undefined();
    if has_map && !is_callable(vm, mapper) {
        return Err(te("map function is not callable"));
    }
    if source.is_nullish() {
        return Err(te("source is null or undefined"));
    }
    if !has_map
        && let (Some(ctor_id), Some(src_id)) = (this.as_object(), source.as_object())
        && vm.heap.header(ctor_id).kind == ObjectKind::NativeFn
        && let Some(code) = vm.heap.header(ctor_id).payload.checked_sub(TAG_TA)
        && code <= u64::from(crate::realm::TYPED_FLOAT64)
        && vm.intrinsics.typed_array_ctors[code as usize] == Some(ctor_id)
        && let Some(proto) = vm.intrinsics.typed_array_protos[code as usize]
        && let Some(kind) = Kind::from_code(code as u8)
        && let Some(encoded) = encode_plain_numeric_array(vm, src_id, kind)
    {
        match encoded? {
            NumericArrayBytes::Inline {
                len,
                byte_len,
                words,
            } => {
                return Ok(Value::from_object(alloc_inline_typed(
                    vm,
                    proto,
                    code as u8,
                    len,
                    byte_len,
                    Some(&words),
                )));
            }
            NumericArrayBytes::Heap { bytes, .. } => {
                return alloc_ta_from_bytes(vm, kind, Some(proto), bytes);
            }
        }
    }
    let this_arg = callback_this(vm, mapper, arg(args, 2));
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(source);
        vm.root_temp(mapper);
        vm.root_temp(this_arg);
        let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let method = get_property(vm, host, source, iter_atom)?;
        if !method.is_nullish() {
            if !is_callable(vm, method) {
                return Err(te("iterator is not callable"));
            }
            let values = collect_iterable_values(vm, host, source, method)?;
            for &value in &values {
                vm.root_temp(value);
            }
            let len = u32::try_from(values.len()).map_err(|_| re("TypedArray length too large"))?;
            let target = construct_from_ctor(vm, host, this, len)?;
            vm.root_temp(target);
            for (index, &value) in values.iter().enumerate() {
                set_mapped(vm, host, target, index as u32, value, mapper, this_arg)?;
            }
            return Ok(target);
        }
        let len = set_source_length(vm, host, source)?;
        let target = construct_from_ctor(vm, host, this, len)?;
        vm.root_temp(target);
        let step_base = vm.heap.roots.len();
        for index in 0..len {
            vm.heap.roots.truncate(step_base);
            let iter_roots = vm.heap.roots.len();
            vm.charge_work(ELEMENT_ACCESS_WORK)?;
            let key = Value::from_number(f64::from(index));
            let value = get_element(vm, host, source, key)?;
            vm.root_temp(value);
            set_mapped(vm, host, target, index, value, mapper, this_arg)?;
            vm.heap.roots.truncate(iter_roots);
        }
        Ok(target)
    })
}

/// Applies `mapper` when present and stores the result element.
#[optimize(size)]
fn set_mapped(
    vm: &mut Vm,
    host: HostRef<'_>,
    target: Value,
    index: u32,
    value: Value,
    mapper: Value,
    this_arg: Value,
) -> R<()> {
    if mapper.is_undefined() {
        return set_result_element(vm, host, target, index, value);
    }
    let key = Value::from_number(f64::from(index));
    let mapped = vm.call_value(mapper, this_arg, &[value, key], host)?;
    let roots = vm.heap.roots.len();
    vm.root_temp(mapped);
    let stored = set_result_element(vm, host, target, index, mapped);
    vm.heap.roots.truncate(roots);
    stored
}

pub(super) fn ta_of(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    if !value_is_constructor(vm, this)? {
        return Err(te("TypedArray.of receiver is not a constructor"));
    }
    let len = u32::try_from(args.len()).map_err(|_| re("TypedArray length too large"))?;
    let target = construct_from_ctor(vm, host, this, len)?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        for &value in args {
            vm.root_temp(value);
        }
        for (index, &value) in args.iter().enumerate() {
            set_result_element(vm, host, target, index as u32, value)?;
        }
        Ok(target)
    })
}

fn set_source_length(vm: &mut Vm, host: HostRef<'_>, source: Value) -> R<u32> {
    if source.is_object() {
        return source_length(vm, host, source);
    }
    // ToObject(source): primitive wrappers inherit length and indexed properties
    // from Number.prototype, String.prototype, etc.
    let value = get_property(vm, host, source, Atom::LENGTH)?;
    length_from_value(vm, host, value)
}

fn store_current(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    index: u32,
    element: TypedElement,
) -> R<()> {
    let Ok(parts) = resolve_ta(vm, this) else {
        return Ok(());
    };
    sync_external_buffer(vm, host, parts.buf);
    store_attached(vm, host, this, index, element)
}

fn try_set_inline_target(
    vm: &mut Vm,
    host: HostRef<'_>,
    this_id: ObjectId,
    offset_int: f64,
    source: Value,
) -> R<Option<()>> {
    let Some((dst_code, dst_len)) = vm.heap.inline_typed_meta(this_id) else {
        return Ok(None);
    };
    let Some(dst_kind) = Kind::from_code(dst_code) else {
        return Ok(None);
    };
    let Some(src_id) = source.as_object() else {
        return Ok(None);
    };
    if let Some((src_code, src_len)) = vm.heap.inline_typed_meta(src_id) {
        let Some(src_kind) = Kind::from_code(src_code) else {
            return Ok(None);
        };
        if src_kind.is_bigint() != dst_kind.is_bigint() {
            return Err(te("cannot convert between BigInt and Number TypedArrays"));
        }
        if offset_int + f64::from(src_len) > f64::from(dst_len) {
            return Err(re("source is too large"));
        }
        if src_code != dst_code {
            return Ok(None);
        }
        let size = dst_kind.elem_size() as usize;
        let byte_len = src_len as usize * size;
        let mut buf = [0u8; 64];
        vm.heap
            .inline_typed_read_bytes(src_id, &mut buf[..byte_len]);
        vm.heap
            .inline_typed_write_bytes(this_id, offset_int as usize * size, &buf[..byte_len]);
        return Ok(Some(()));
    }
    if vm.heap.external.has_host_objects() {
        sync_view_buffer(vm, host, src_id);
    }
    let Ok(src_parts) = resolve_ta_borrowed(vm, source) else {
        return Ok(None);
    };
    if buffer_ref(vm, src_parts.buf)?.is_detached() || src_parts.oob {
        return Err(te("source TypedArray is out of bounds"));
    }
    if src_parts.kind.is_bigint() != dst_kind.is_bigint() {
        return Err(te("cannot convert between BigInt and Number TypedArrays"));
    }
    let src_len = src_parts.view.length;
    if offset_int + f64::from(src_len) > f64::from(dst_len) {
        return Err(re("source is too large"));
    }
    if src_parts.kind != dst_kind || external_buffer_handle(vm, src_parts.buf).is_some() {
        return Ok(None);
    }
    let size = dst_kind.elem_size() as usize;
    let byte_len = src_len as usize * size;
    let mut buf = [0u8; 64];
    {
        let src = buffer_ref(vm, src_parts.buf)?;
        if !src.is_local() {
            return Ok(None);
        }
        let src_start = src_parts.view.byte_offset as usize;
        let Some(committed) = src.committed() else {
            return Ok(None);
        };
        if src_start < committed.len() {
            let copy_len = (committed.len() - src_start).min(byte_len);
            buf[..copy_len].copy_from_slice(&committed[src_start..src_start + copy_len]);
        }
    }
    vm.heap
        .inline_typed_write_bytes(this_id, offset_int as usize * size, &buf[..byte_len]);
    Ok(Some(()))
}

pub(super) fn ta_set(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this_id = this
        .as_object()
        .ok_or_else(|| te("TypedArray method receiver is invalid"))?;
    let offset_value = arg(args, 1);
    let source = arg(args, 0);
    let (target, offset_int) = if vm.heap.is_inline_typed(this_id) {
        let offset_int = if offset_value.is_undefined() {
            0.0
        } else {
            let number = to_num(vm, host, offset_value)?;
            number_ops::to_integer_or_infinity(number)
        };
        if offset_int < 0.0 {
            return Err(re("offset is out of bounds"));
        }
        if try_set_inline_target(vm, host, this_id, offset_int, source)?.is_some() {
            return Ok(Value::UNDEFINED);
        }
        (ta_checked_write(vm, this)?, offset_int)
    } else if offset_value.is_undefined() {
        (ta_checked_write(vm, this)?, 0.0)
    } else {
        let parts = resolve_ta(vm, this)?;
        if buffer_is_immutable(vm, parts.buf) {
            return Err(te("immutable ArrayBuffer"));
        }
        let number = to_num(vm, host, offset_value)?;
        let offset_int = number_ops::to_integer_or_infinity(number);
        if offset_int < 0.0 {
            return Err(re("offset is out of bounds"));
        }
        (ta_checked_write(vm, this)?, offset_int)
    };
    if let Some(id) = source.as_object() {
        if let Some((src_code, src_len)) = vm.heap.inline_typed_meta(id) {
            let src_kind = Kind::from_code(src_code)
                .ok_or_else(|| te("TypedArray method receiver is invalid"))?;
            if src_kind.is_bigint() != target.kind.is_bigint() {
                return Err(te("cannot convert between BigInt and Number TypedArrays"));
            }
            if offset_int + f64::from(src_len) > f64::from(target.view.length) {
                return Err(re("source is too large"));
            }
            if src_code == target.kind.code() {
                let size = target.kind.elem_size() as usize;
                let byte_len = src_len as usize * size;
                let mut buf = [0u8; 64];
                vm.heap.inline_typed_read_bytes(id, &mut buf[..byte_len]);
                let dst_start = target.view.byte_offset as usize + offset_int as usize * size;
                store_bytes(vm, host, target.buf, dst_start, &buf[..byte_len])?;
                return Ok(Value::UNDEFINED);
            }
        }
        if vm.heap.external.has_host_objects() {
            sync_view_buffer(vm, host, id);
        }
        let src_result = if vm.heap.is_inline_typed(id) {
            resolve_ta(vm, source)
        } else {
            resolve_ta_borrowed(vm, source)
        };
        if let Ok(src_parts) = src_result {
            if buffer_ref(vm, src_parts.buf)?.is_detached() || src_parts.oob {
                return Err(te("source TypedArray is out of bounds"));
            }
            if src_parts.kind.is_bigint() != target.kind.is_bigint() {
                return Err(te("cannot convert between BigInt and Number TypedArrays"));
            }
            let source_len = src_parts.view.length;
            if offset_int + f64::from(source_len) > f64::from(target.view.length) {
                return Err(re("source is too large"));
            }
            let offset = offset_int as u32;
            if src_parts.kind == target.kind {
                let size = target.kind.elem_size() as usize;
                let byte_len = (source_len as usize)
                    .checked_mul(size)
                    .ok_or_else(|| re("source is too large"))?;
                let src_start = src_parts.view.byte_offset as usize;
                let dst_start = target.view.byte_offset as usize + offset as usize * size;
                super::bytes::copy_between(
                    vm,
                    host,
                    src_parts.buf,
                    src_start,
                    target.buf,
                    dst_start,
                    byte_len,
                )?;
                return Ok(Value::UNDEFINED);
            }
            let start = target.view.byte_offset + offset * target.kind.elem_size();
            let bytes = copy_view_as(vm, host, &src_parts, target.kind)?;
            store_bytes(vm, host, target.buf, start as usize, &bytes)?;
            return Ok(Value::UNDEFINED);
        }
    }
    if source.is_nullish() {
        return Err(te("source is null or undefined"));
    }
    let source_len = set_source_length(vm, host, source)?;
    if offset_int + f64::from(source_len) > f64::from(target.view.length) {
        return Err(re("source is too large"));
    }
    let offset = offset_int as u32;
    for index in 0..source_len {
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        let key = Value::from_number(f64::from(index));
        let value = get_element(vm, host, source, key)?;
        let element = value_to_element(vm, host, target.kind, value)?;
        let target_index = offset + index;
        store_current(vm, host, this, target_index, element)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn ta_subarray(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = resolve_ta(vm, this)?;
    let detached = buffer_ref(vm, parts.buf)?.is_detached();
    let src_len = if detached || parts.oob {
        0
    } else {
        parts.view.length
    };
    let size = parts.kind.elem_size();
    let begin = norm_rel(vm, host, arg(args, 0), src_len, 0)?;
    let end_arg = arg(args, 1);
    let (end, tracking) = if end_arg.is_undefined() {
        (src_len, parts.tracking)
    } else {
        let end = norm_rel(vm, host, end_arg, src_len, src_len)?;
        (end.max(begin), false)
    };
    let byte_offset = begin
        .checked_mul(size)
        .and_then(|span| parts.view.byte_offset.checked_add(span))
        .ok_or_else(|| re("byte offset is out of bounds"))?;
    let new_length = end - begin;
    let default = default_ta_ctor(vm, parts.kind)?;
    let ctor = species_constructor(vm, host, this, default, value_is_constructor)?;
    let (resizable, shared, growable, _) = buffer_meta(vm, parts.buf);
    let plain = ctor.to_bits() == default.to_bits()
        && !buffer_ref(vm, parts.buf)?.is_detached()
        && !parts.oob
        && !tracking
        && !resizable
        && !shared
        && !growable
        && external_buffer_handle(vm, parts.buf).is_none();
    if plain && let Some(proto) = vm.intrinsics.typed_array_protos[usize::from(parts.kind.code())] {
        return with_roots(vm, |vm| {
            vm.root_temp(this);
            let code = parts.kind.code();
            let view =
                alloc_view_flags(vm, parts.buf, byte_offset, new_length, code, Some(proto), 0);
            Ok(Value::from_object(view))
        });
    }
    let buf_value = Value::from_object(parts.buf);
    let offset_value = Value::from_number(f64::from(byte_offset));
    let length_value = Value::from_number(f64::from(new_length));
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(buf_value);
        let result = if tracking {
            construct_value_inner(vm, host, ctor, &[buf_value, offset_value])?
        } else {
            let args = [buf_value, offset_value, length_value];
            construct_value_inner(vm, host, ctor, &args)?
        };
        resolve_ta(vm, result).map_err(|_| te("species constructor returned a non-TypedArray"))?;
        Ok(result)
    })
}

pub(super) fn ta_copyin(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked_write(vm, this)?;
    let len = parts.view.length;
    let target = norm_rel(vm, host, arg(args, 0), len, 0)?;
    let start = norm_rel(vm, host, arg(args, 1), len, 0)?;
    let end = norm_rel(vm, host, arg(args, 2), len, len)?;
    if start < end && target < len {
        let current = ta_checked_write(vm, this)?;
        let view_len = current.view.length;
        if target < view_len {
            let count = (end - start)
                .min(len - target)
                .min(view_len.saturating_sub(start))
                .min(view_len - target);
            if count > 0 {
                vm.charge_work(u64::from(count))?;
                let (kind, offset) = {
                    let data = buffer_ref(vm, current.buf)?;
                    let (kind, offset, _) = typed_array_ops::checked_view(data, &current.view)?;
                    (kind, offset)
                };
                let from_end = start
                    .checked_add(count)
                    .ok_or_else(|| re("copyWithin overflow"))?;
                let to_end = target
                    .checked_add(count)
                    .ok_or_else(|| re("copyWithin overflow"))?;
                if from_end > current.view.length || to_end > current.view.length {
                    return Err(re("copyWithin range is out of bounds"));
                }
                let size = kind.elem_size() as usize;
                let source = offset + start as usize * size;
                let dst = offset + target as usize * size;
                let bytes = count as usize * size;
                let need = buffer_ref(vm, current.buf)?
                    .copy_within_need_end(source, dst, bytes)
                    .ok_or_else(|| te("TypedArray view is out of bounds"))?;
                let slot = vm.heap.header(current.buf).payload as u32;
                if need > 0 && !vm.heap.commit_array_buffer(slot, need) {
                    return Err(re("ArrayBuffer allocation failed"));
                }
                buffer_mut(vm, current.buf)?.copy_within_committed(source, dst, bytes);
            }
        }
    }
    Ok(this)
}

fn sort_values(vm: &mut Vm, host: HostRef<'_>, values: &mut [Value], comparator: Value) -> R<()> {
    crate::builtins::sort::merge_sort_values(values, &mut |left, right| {
        let result = vm.call_value(comparator, Value::UNDEFINED, &[left, right], host)?;
        let number = to_num(vm, host, result)?;
        if number.is_nan() || number == 0.0 {
            Ok(Ordering::Equal)
        } else if number < 0.0 {
            Ok(Ordering::Less)
        } else {
            Ok(Ordering::Greater)
        }
    })
}

pub(super) fn convert_values(
    vm: &mut Vm,
    host: HostRef<'_>,
    kind: Kind,
    values: &[Value],
) -> R<Vec<TypedElement>> {
    let mut out: Vec<TypedElement> = Vec::new();
    out.try_reserve_exact(values.len())
        .map_err(|_| re("ArrayBuffer allocation failed"))?;
    for &value in values {
        out.push(value_to_element(vm, host, kind, value)?);
    }
    Ok(out)
}

#[optimize(size)]
fn sorted_elements(
    vm: &mut Vm,
    host: HostRef<'_>,
    parts: &ResolvedView,
    comparator: Value,
) -> R<Vec<TypedElement>> {
    let mut values = read_values(vm, host, parts)?;
    sort_values(vm, host, &mut values, comparator)?;
    convert_values(vm, host, parts.kind, &values)
}

pub(super) fn sort_typed(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let comparator = arg(args, 0);
    if !comparator.is_undefined() && !is_callable(vm, comparator) {
        return Err(te("comparator is not callable"));
    }
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    if comparator.is_undefined() {
        let offset = parts.view.byte_offset as usize;
        let committed = buffer_ref(vm, parts.buf)?.committed_len();
        if parts.view.length >= 2 && offset < committed {
            let byte_end = offset + parts.view.length as usize * parts.kind.elem_size() as usize;
            let slot = vm.heap.header(parts.buf).payload as u32;
            if !vm.heap.commit_array_buffer(slot, byte_end) {
                return Err(re("ArrayBuffer allocation failed"));
            }
        }
        typed_array_ops::sort_numeric(&mut *buffer_mut(vm, parts.buf)?, &parts.view)?;
        return Ok(this);
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let out = sorted_elements(vm, host, &parts, comparator)?;
        for (index, &element) in out.iter().enumerate() {
            store_current(vm, host, this, index as u32, element)?;
        }
        Ok(this)
    })
}

pub(super) fn ta_to_sorted(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let comparator = arg(args, 0);
    if comparator.is_undefined() {
        let bytes = copy_view_bytes(vm, host, &parts)?;
        let proto = typed_array_proto_for_kind(vm, host, parts.kind);
        let result = alloc_ta_from_bytes(vm, parts.kind, proto, bytes)?;
        let next = resolve_ta(vm, result)?;
        typed_array_ops::sort_numeric(&mut *buffer_mut(vm, next.buf)?, &next.view)?;
        return Ok(result);
    }
    if !is_callable(vm, comparator) {
        return Err(te("comparator is not callable"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let out = sorted_elements(vm, host, &parts, comparator)?;
        let proto = typed_array_proto_for_kind(vm, host, parts.kind);
        alloc_ta_filled(vm, parts.kind, proto, &out)
    })
}

pub(super) fn ta_with(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let trunc = to_trunc(vm, host, arg(args, 0))?;
    let actual = if trunc < 0.0 {
        f64::from(len) + trunc
    } else {
        trunc
    };
    let element = value_to_element(vm, host, parts.kind, arg(args, 1))?;
    if actual < 0.0 || actual > f64::from(u32::MAX) {
        return Err(re("index is out of range"));
    }
    let index = actual as u32;
    if !has_iter_index(vm, this, index)? {
        return Err(re("index is out of range"));
    }
    let proto = typed_array_proto_for_kind(vm, host, parts.kind);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut elements = reserved_vec::<TypedElement>(len as usize)?;
        for k in 0..len {
            let element = if k == index {
                element
            } else {
                let value = get_iter_value(vm, host, this, k)?;
                value_to_element(vm, host, parts.kind, value)?
            };
            elements.push(element);
        }
        alloc_ta_filled(vm, parts.kind, proto, &elements)
    })
}

fn search_element(vm: &Vm, kind: Kind, search: Value, same_zero: bool) -> Option<TypedElement> {
    if kind.is_bigint() {
        let id = search.as_bigint()?;
        return bigint_search_element(kind, vm.heap.bigint(id)?);
    }
    let value = search.as_f64()?;
    if value.is_nan() && !same_zero {
        return None;
    }
    Some(TypedElement::Number(value))
}

fn bigint_search_element(kind: Kind, big: &crate::bigint::BigInt) -> Option<TypedElement> {
    use crate::bigint::Sign;
    let (sign, digits) = big.to_u64_digits();
    if digits.len() > 1 {
        return None;
    }
    let magnitude = digits.first().copied().unwrap_or(0);
    if kind == Kind::BigInt64 {
        return match sign {
            Sign::Zero => Some(TypedElement::BigInt(0)),
            Sign::Minus if magnitude <= i64::MAX as u64 + 1 => {
                Some(TypedElement::BigInt((magnitude as i64).wrapping_neg()))
            }
            Sign::Plus if magnitude <= i64::MAX as u64 => {
                Some(TypedElement::BigInt(magnitude as i64))
            }
            _ => None,
        };
    }
    if sign == Sign::Minus {
        return None;
    }
    Some(TypedElement::BigUint(magnitude))
}

fn has_iter_index(vm: &mut Vm, this: Value, index: u32) -> R<bool> {
    let Ok(parts) = resolve_ta(vm, this) else {
        return Ok(false);
    };
    let data = buffer_ref(vm, parts.buf)?;
    Ok(!data.is_detached() && !parts.oob && index < parts.view.length)
}

fn refresh_view(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> R<(ResolvedView, u32)> {
    let parts = resolve_ta(vm, this)?;
    sync_external_buffer(vm, host, parts.buf);
    let parts = resolve_ta(vm, this)?;
    let valid = if buffer_ref(vm, parts.buf)?.is_detached() || parts.oob {
        0
    } else {
        parts.view.length
    };
    Ok((parts, valid))
}

/// Shared forward scan for `indexOf` (strict) and `includes` (SameValueZero).
fn search_forward(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    args: &[Value],
    same_zero: bool,
) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    let missing = if same_zero {
        b(false)
    } else {
        Value::from_i32(-1)
    };
    if len == 0 {
        return Ok(missing);
    }
    let from = norm_rel(vm, host, arg(args, 1), len, 0)?;
    let search = arg(args, 0);
    let (parts, valid_len) = refresh_view(vm, host, this)?;
    if search.is_undefined() {
        if same_zero {
            return Ok(b(from < len && valid_len < len));
        }
        return Ok(missing);
    }
    let Some(target) = search_element(vm, parts.kind, search, same_zero) else {
        return Ok(missing);
    };
    let scan_end = len.min(valid_len);
    if from >= scan_end {
        return Ok(missing);
    }
    vm.charge_work(u64::from(scan_end - from))?;
    let mut scan_view = parts.view;
    scan_view.length = scan_end;
    let data = buffer_ref(vm, parts.buf)?;
    if same_zero {
        let found = typed_array_ops::includes(data, &scan_view, target, from)?;
        return Ok(b(found.is_some()));
    }
    let found = typed_array_ops::index_of(data, &scan_view, target, from)?;
    Ok(found.map_or(Value::from_i32(-1), |index| {
        Value::from_number(f64::from(index))
    }))
}

pub(super) fn ta_index_of(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    search_forward(vm, host, this, args, false)
}

pub(super) fn ta_rindex(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    if len == 0 {
        return Ok(Value::from_i32(-1));
    }
    let start = if args.len() < 2 {
        len - 1
    } else {
        let Some(start) = from_end(vm, host, arg(args, 1), len)? else {
            return Ok(Value::from_i32(-1));
        };
        start
    };
    let search = arg(args, 0);
    let (parts, valid_len) = refresh_view(vm, host, this)?;
    if search.is_undefined() {
        return Ok(Value::from_i32(-1));
    }
    let Some(target) = search_element(vm, parts.kind, search, false) else {
        return Ok(Value::from_i32(-1));
    };
    if valid_len == 0 {
        return Ok(Value::from_i32(-1));
    }
    let last = start.min(valid_len - 1);
    vm.charge_work(u64::from(last) + 1)?;
    let data = buffer_ref(vm, parts.buf)?;
    let found = typed_array_ops::last_index_of(data, &parts.view, target, last)?;
    Ok(found.map_or(Value::from_i32(-1), |index| {
        Value::from_number(f64::from(index))
    }))
}

pub(super) fn ta_includes(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    search_forward(vm, host, this, args, true)
}

#[derive(Clone, Copy)]
pub(super) enum JoinMode {
    Text,
    Locale,
}

/// Joins the live elements of a view with `separator`, rendering each as text.
#[optimize(size)]
pub(super) fn join_typed(
    vm: &mut Vm,
    host: HostRef<'_>,
    this: Value,
    len: u32,
    separator: &str,
    args: &[Value],
    mode: JoinMode,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let sep_units: Vec<u16> = if separator.is_ascii() {
            Vec::new()
        } else {
            separator.encode_utf16().collect()
        };
        let sep_text = if separator.is_ascii() {
            Text::Latin1(separator.as_bytes())
        } else {
            Text::Utf16(&sep_units)
        };
        let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
        let step_base = vm.heap.roots.len();
        for index in 0..len {
            vm.heap.roots.truncate(step_base);
            let iter_roots = vm.heap.roots.len();
            if index > 0 {
                out.push_text(sep_text);
            }
            let Some(value) = get_iter_element(vm, host, this, index)? else {
                continue;
            };
            vm.root_temp(value);
            let text_id = match mode {
                JoinMode::Text => to_str(vm, host, value)?,
                JoinMode::Locale => {
                    let atom = vm.atoms.intern("toLocaleString");
                    let func = get_property(vm, host, value, atom)?;
                    let locale_args = [arg(args, 0), arg(args, 1)];
                    let called = vm.call_value(func, value, &locale_args, host)?;
                    vm.root_temp(called);
                    to_str(vm, host, called)?
                }
            };
            out.push_string(&vm.heap.strings, text_id);
            vm.heap.roots.truncate(iter_roots);
        }
        let (id, buf) = out.try_finish_pooled(&mut vm.heap.strings)?;
        vm.scratch.put_bytes(buf);
        Ok(Value::from_string(id))
    })
}

pub(super) fn ta_join(vm: &mut Vm, host: HostRef<'_>, this: Value, args: &[Value]) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    let separator = if arg(args, 0).is_undefined() {
        ",".to_owned()
    } else {
        to_text(vm, host, arg(args, 0))?
    };
    vm.charge_work(u64::from(len))?;
    join_typed(vm, host, this, len, &separator, args, JoinMode::Text)
}
