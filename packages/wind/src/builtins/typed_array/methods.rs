// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! TypedArray constructors, conversions, and prototype method implementations.

use core::cmp::Ordering;

pub(super) use super::construct::{make_typed_array, make_typed_array_proto};

use super::bytes::{copy_view_as, load_element, store_bytes, store_element};
use super::view::{
    ResolvedView, TAG_TA, alloc_ta_filled, alloc_view, alloc_view_tracked, buffer_byte_len,
    buffer_is_immutable, buffer_meta, buffer_mut, buffer_ref, ctor_id, element_to_value,
    external_buffer_handle, from_end, from_start, norm_rel, re, read_values, resolve_ta,
    sync_external_buffer, sync_view_buffer, ta_checked, ta_checked_write, ta_elems, te, to_index,
    to_length, to_typed_array_length, typed_array_proto_for_kind, value_to_element,
};
use super::{DETACHED, callback_this, kind_name};
use crate::atom::Atom;
use crate::builtins::symbol::{SYMBOL_ITERATOR, SYMBOL_SPECIES};
use crate::builtins::typed_array_ops::{self, TypedArrayKind as Kind, TypedElement};
use crate::builtins::{FALSE, R, TRUE, arg, array_len, number_ops, sval, to_bool, to_text, with_roots};
use crate::builtins::to_num;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{
    ELEMENT_ACCESS_WORK, Vm, construct_value_inner, get_element, get_property, value_is_constructor,
};

pub(super) fn is_callable(vm: &Vm, value: Value) -> bool {
    crate::builtins::proxy::is_callable_value(vm, value)
}

pub(super) fn ta_from_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    buf: ObjectId,
    args: &[Value],
    kind: Kind,
    proto: ObjectId,
) -> R<Value> {
    let explicit = args.get(2).is_some_and(|value| !value.is_undefined());
    let offset = if args.get(1).is_some_and(|value| !value.is_undefined()) {
        to_index(vm, host, arg(args, 1))?
    } else {
        0
    };
    let size = kind.elem_size();
    if offset % size != 0 {
        return Err(re(&format!(
            "start offset of {} should be a multiple of {}",
            kind_name(kind),
            size
        )));
    }
    let explicit_length = if explicit {
        Some(to_typed_array_length(vm, host, arg(args, 2))?)
    } else {
        None
    };
    sync_external_buffer(vm, host, buf);
    if buffer_ref(vm, buf)?.detached {
        return Err(te(DETACHED));
    }
    let (resizable, _, growable, _) = buffer_meta(vm, buf);
    let tracking = explicit_length.is_none() && (resizable || growable);
    let total = buffer_byte_len(vm, buf) as u32;
    let length = match explicit_length {
        Some(length) => {
            let span = length
                .checked_mul(size)
                .and_then(|span| offset.checked_add(span))
                .ok_or_else(|| re("byte length is out of bounds"))?;
            if span > total {
                return Err(re("byte length is out of bounds"));
            }
            length
        }
        None => {
            if !tracking && !total.is_multiple_of(size) {
                return Err(re(&format!(
                    "byte length of {} should be a multiple of {}",
                    kind_name(kind),
                    size
                )));
            }
            if offset > total {
                return Err(re("byte offset is out of bounds"));
            }
            (total - offset) / size
        }
    };
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(buf));
        let view = if tracking {
            alloc_view_tracked(vm, buf, offset, length, kind.code(), Some(proto))
        } else {
            alloc_view(vm, buf, offset, length, kind.code(), Some(proto))
        };
        Ok(Value::from_object(view))
    })
}

pub(super) fn source_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> R<u32> {
    let Some(id) = source.as_object() else {
        return Err(te("source is not an object"));
    };
    if vm.heap.kind_of(id) == ObjectKind::Array {
        return Ok(array_len(vm, id));
    }
    let atom = crate::atom::Atom::LENGTH;
    let value = get_property(vm, host, source, atom)?;
    let length = to_length(vm, host, value)?;
    u32::try_from(length).map_err(|_| {
        re(&format!(
            "Invalid typed array length: {}",
            crate::builtins::describe::value_text(vm, value)
        ))
    })
}

pub(super) fn collect_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    kind: Kind,
    len: u32,
) -> R<Vec<TypedElement>> {
    let mut out = Vec::new();
    for index in 0..len {
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        let key = Value::from_number(f64::from(index));
        let value = get_element(vm, host, source, key)?;
        out.push(value_to_element(vm, host, kind, value)?);
    }
    Ok(out)
}

fn close_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value) {
    let return_atom = crate::atom::Atom::RETURN;
    if let Ok(method) = get_property(vm, host, iterator, return_atom)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
}

pub(super) fn collect_iterable_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    method: Value,
) -> R<Vec<Value>> {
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
        let mut values = Vec::new();
        let mut finished = false;
        let result = (|| {
            loop {
                vm.charge_work(ELEMENT_ACCESS_WORK)?;
                let step = vm.call_value(next, iterator, &[], host)?;
                if !step.is_object() {
                    return Err(te("iterator result is not an object"));
                }
                vm.root_temp(step);
                let done = get_property(vm, host, step, done_atom)?;
                if to_bool(vm, done) {
                    finished = true;
                    break;
                }
                let value = get_property(vm, host, step, value_atom)?;
                vm.root_temp(value);
                values.push(value);
            }
            Ok(values)
        })();
        match result {
            Ok(values) => Ok(values),
            Err(err) => {
                if !finished {
                    let thrown = vm.take_thrown_value(&err);
                    close_iterator(vm, host, iterator);
                    if let Some(value) = thrown {
                        let returned = err.clone();
                        vm.record_thrown_value(err, value);
                        return Err(returned);
                    }
                }
                Err(err)
            }
        }
    })
}

fn default_ta_ctor(vm: &mut Vm, kind: Kind) -> R<Value> {
    vm.intrinsics.typed_array_ctors[usize::from(kind.code())]
        .map(Value::from_object)
        .filter(|value| value_is_constructor(vm, *value))
        .ok_or_else(|| te("missing TypedArray constructor"))
}

fn species_constructor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    default: Value,
) -> R<Value> {
    let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
    let ctor = get_property(vm, host, target, ctor_atom)?;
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
    if !value_is_constructor(vm, species) {
        return Err(te("species constructor is not a constructor"));
    }
    Ok(species)
}

pub(super) fn species_create(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: Kind,
    args: &[Value],
    min_len: Option<u32>,
) -> R<Value> {
    let default = default_ta_ctor(vm, kind)?;
    let ctor = species_constructor(vm, host, this, default)?;
    let result = construct_value_inner(vm, host, ctor, args)?;
    let parts =
        resolve_ta(vm, result).map_err(|_| te("species constructor returned a non-TypedArray"))?;
    if parts.kind.is_bigint() != kind.is_bigint() {
        return Err(te("mismatched TypedArray content type"));
    }
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    if let Some(min_len) = min_len {
        let attached = !buffer_ref(vm, parts.buf)?.detached && !parts.oob;
        if !attached || parts.view.length < min_len {
            return Err(te("species result length is too small"));
        }
    }
    Ok(result)
}

pub(super) fn get_iter_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    index: u32,
) -> R<Value> {
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    if data.detached || parts.oob || index >= parts.view.length {
        return Ok(Value::UNDEFINED);
    }
    let element = if external_buffer_handle(vm, parts.buf).is_some() {
        load_element(vm, host, &parts, index)?
    } else {
        match typed_array_ops::get_elem(data, &parts.view, index)? {
            Some(element) => element,
            None => return Ok(Value::UNDEFINED),
        }
    };
    element_to_value(vm, parts.kind, element)
}

pub(super) fn set_result_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    index: u32,
    value: Value,
) -> R<()> {
    let Ok(parts) = resolve_ta(vm, result) else {
        return Ok(());
    };
    let element = value_to_element(vm, host, parts.kind, value)?;
    let Ok(current) = resolve_ta(vm, result) else {
        return Ok(());
    };
    {
        let data = buffer_ref(vm, current.buf)?;
        if data.detached || current.oob || index >= current.view.length {
            return Ok(());
        }
    }
    store_element(vm, host, &current, index, element)
}

fn super_ta_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: Kind,
) -> Option<ObjectId> {
    let default = default_ta_ctor(vm, kind).ok()?;
    let atom = crate::atom::Atom::PROTOTYPE;
    let base = get_property(vm, host, default, atom).ok()?.as_object()?;
    super::view::super_proto_for(vm, this, base)
}

macro_rules! ta_ctors {
    ($($name:ident => $kind:ident;)+) => {
        $(
            pub(super) fn $name(
                vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, a: &[Value]
            ) -> R<Value> {
                if let Ok(ctor) = ctor_id(vm, this, TAG_TA + Kind::$kind.code() as u64) {
                    return make_typed_array(vm, host, a, Kind::$kind, ctor);
                }
                if let Some(proto) = super_ta_proto(vm, host, this, Kind::$kind) {
                    return make_typed_array_proto(vm, host, a, Kind::$kind, proto);
                }
                Err(te("constructor requires new"))
            }
        )+
    };
}

ta_ctors! {
    int8_array_ctor => Int8;
    uint8_array_ctor => Uint8;
    uint8_clamped_array_ctor => Uint8Clamped;
    int16_array_ctor => Int16;
    uint16_array_ctor => Uint16;
    int32_array_ctor => Int32;
    uint32_array_ctor => Uint32;
    float16_array_ctor => Float16;
    float32_array_ctor => Float32;
    float64_array_ctor => Float64;
    big_int64_array_ctor => BigInt64;
    big_uint64_array_ctor => BigUint64;
}

fn construct_from_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor: Value,
    len: u32,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        let len_value = Value::from_number(f64::from(len));
        let result = construct_value_inner(vm, host, ctor, &[len_value])?;
        vm.root_temp(result);
        let parts =
            resolve_ta(vm, result).map_err(|_| te("constructor did not return a TypedArray"))?;
        if buffer_is_immutable(vm, parts.buf) {
            return Err(te("immutable ArrayBuffer"));
        }
        let attached = !buffer_ref(vm, parts.buf)?.detached && !parts.oob;
        if !attached || parts.view.length < len {
            return Err(te("TypedArray result length is too small"));
        }
        Ok(result)
    })
}

pub(super) fn ta_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !value_is_constructor(vm, this) {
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
                let key = Value::from_number(index as f64);
                let mapped = if has_map {
                    let mapped = vm.call_value(mapper, this_arg, &[value, key], host)?;
                    vm.root_temp(mapped);
                    mapped
                } else {
                    value
                };
                set_result_element(vm, host, target, index as u32, mapped)?;
            }
            return Ok(target);
        }
        let len = set_source_length(vm, host, source)?;
        let target = construct_from_ctor(vm, host, this, len)?;
        vm.root_temp(target);
        for index in 0..len {
            vm.charge_work(ELEMENT_ACCESS_WORK)?;
            let key = Value::from_number(f64::from(index));
            let value = get_element(vm, host, source, key)?;
            vm.root_temp(value);
            let mapped = if has_map {
                let mapped = vm.call_value(mapper, this_arg, &[value, key], host)?;
                vm.root_temp(mapped);
                mapped
            } else {
                value
            };
            set_result_element(vm, host, target, index, mapped)?;
        }
        Ok(target)
    })
}

pub(super) fn ta_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !value_is_constructor(vm, this) {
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

fn set_source_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> R<u32> {
    if source.is_object() {
        return source_length(vm, host, source);
    }
    // ToObject(source): primitive wrappers inherit length and indexed properties
    // from Number.prototype, String.prototype, etc.
    let atom = crate::atom::Atom::LENGTH;
    let value = get_property(vm, host, source, atom)?;
    let length = to_length(vm, host, value)?;
    u32::try_from(length).map_err(|_| {
        re(&format!(
            "Invalid typed array length: {}",
            crate::builtins::describe::value_text(vm, value)
        ))
    })
}

fn store_current(vm: &mut Vm, this: Value, index: u32, element: TypedElement) -> R<()> {
    let Ok(parts) = resolve_ta(vm, this) else {
        return Ok(());
    };
    {
        let data = buffer_ref(vm, parts.buf)?;
        if data.detached || parts.oob || index >= parts.view.length {
            return Ok(());
        }
    }
    let mut data = buffer_mut(vm, parts.buf)?;
    let _ = typed_array_ops::set_elem(&mut data, &parts.view, index, element)?;
    Ok(())
}

pub(super) fn ta_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = resolve_ta(vm, this)?;
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    let offset_value = arg(args, 1);
    let offset_int = if offset_value.is_undefined() {
        0.0
    } else {
        let number = to_num(vm, host, offset_value)?;
        number_ops::to_integer_or_infinity(number)
    };
    if offset_int < 0.0 {
        return Err(re("offset is out of bounds"));
    }
    let target = ta_checked_write(vm, this)?;
    let source = arg(args, 0);
    if let Some(id) = source.as_object() {
        sync_view_buffer(vm, host, id);
    }
    if source.is_object()
        && let Ok(src_parts) = resolve_ta(vm, source)
    {
        if buffer_ref(vm, src_parts.buf)?.detached || src_parts.oob {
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
        let start = target.view.byte_offset + offset * target.kind.elem_size();
        let bytes = copy_view_as(vm, host, &src_parts, target.kind)?;
        store_bytes(vm, host, target.buf, start as usize, &bytes)?;
        return Ok(Value::UNDEFINED);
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
        store_current(vm, this, target_index, element)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn ta_subarray(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = resolve_ta(vm, this)?;
    let data = buffer_ref(vm, parts.buf)?;
    let src_len = if data.detached || parts.oob {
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
    let ctor = species_constructor(vm, host, this, default)?;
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

pub(super) fn ta_copyin(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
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
                let mut data = buffer_mut(vm, current.buf)?;
                typed_array_ops::copy_within(&mut data, &current.view, start, target, count)?;
            }
        }
    }
    Ok(this)
}

fn sort_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut [Value],
    comparator: Value,
) -> R<()> {
    crate::builtins::sort::merge_sort_values(values, |left, right| {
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
    host: &mut dyn HostHooks<Vm>,
    kind: Kind,
    values: &[Value],
) -> R<Vec<TypedElement>> {
    let convert = |&value: &Value| value_to_element(vm, host, kind, value);
    values.iter().map(convert).collect()
}

pub(super) fn ta_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let comparator = arg(args, 0);
    if !comparator.is_undefined() && !is_callable(vm, comparator) {
        return Err(te("comparator is not callable"));
    }
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    if comparator.is_undefined() {
        typed_array_ops::sort_numeric(&mut *buffer_mut(vm, parts.buf)?, &parts.view)?;
        return Ok(this);
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let mut values = read_values(vm, &parts)?;
        sort_values(vm, host, &mut values, comparator)?;
        let out = convert_values(vm, host, parts.kind, &values)?;
        for (index, &element) in out.iter().enumerate() {
            store_current(vm, this, index as u32, element)?;
        }
        Ok(this)
    })
}

pub(super) fn ta_to_sorted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let comparator = arg(args, 0);
    if comparator.is_undefined() {
        let elems = ta_elems(vm, &parts, 0, parts.view.length)?;
        let proto = typed_array_proto_for_kind(vm, host, parts.kind);
        let result = alloc_ta_filled(vm, parts.kind, proto, &elems)?;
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
        let mut values = read_values(vm, &parts)?;
        sort_values(vm, host, &mut values, comparator)?;
        let out = convert_values(vm, host, parts.kind, &values)?;
        let proto = typed_array_proto_for_kind(vm, host, parts.kind);
        alloc_ta_filled(vm, parts.kind, proto, &out)
    })
}

pub(super) fn ta_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let number = to_num(vm, host, arg(args, 0))?;
    let trunc = if number.is_nan() { 0.0 } else { number.trunc() };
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
        let mut elems = Vec::with_capacity(len as usize);
        for k in 0..len {
            if k == index {
                elems.push(element);
            } else {
                let value = get_iter_value(vm, host, this, k)?;
                elems.push(value_to_element(vm, host, parts.kind, value)?);
            }
        }
        alloc_ta_filled(vm, parts.kind, proto, &elems)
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

fn bigint_search_element(kind: Kind, big: &num_bigint::BigInt) -> Option<TypedElement> {
    use num_bigint::Sign;
    let (sign, digits) = big.to_u64_digits();
    if digits.len() > 1 {
        return None;
    }
    let magnitude = digits.first().copied().unwrap_or(0);
    if kind == Kind::BigInt64 {
        return match sign {
            Sign::NoSign => Some(TypedElement::BigInt(0)),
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

pub(super) fn has_iter_index(vm: &mut Vm, this: Value, index: u32) -> R<bool> {
    let Ok(parts) = resolve_ta(vm, this) else {
        return Ok(false);
    };
    let data = buffer_ref(vm, parts.buf)?;
    Ok(!data.detached && !parts.oob && index < parts.view.length)
}

fn refresh_view(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> R<(ResolvedView, u32)> {
    let parts = resolve_ta(vm, this)?;
    sync_external_buffer(vm, host, parts.buf);
    let parts = resolve_ta(vm, this)?;
    let valid = if buffer_ref(vm, parts.buf)?.detached || parts.oob {
        0
    } else {
        parts.view.length
    };
    Ok((parts, valid))
}

pub(super) fn ta_index_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    if len == 0 {
        return Ok(Value::from_i32(-1));
    }
    let from = from_start(vm, host, arg(args, 1), len)?;
    let search = arg(args, 0);
    let (parts, valid_len) = refresh_view(vm, host, this)?;
    if search.is_undefined() {
        return Ok(if from < len && valid_len < len {
            Value::from_number(f64::from(from.max(valid_len)))
        } else {
            Value::from_i32(-1)
        });
    }
    let Some(target) = search_element(vm, parts.kind, search, false) else {
        return Ok(Value::from_i32(-1));
    };
    let scan_end = len.min(valid_len);
    if from >= scan_end {
        return Ok(Value::from_i32(-1));
    }
    vm.charge_work(u64::from(scan_end - from))?;
    let mut scan_view = parts.view;
    scan_view.length = scan_end;
    let data = buffer_ref(vm, parts.buf)?;
    let found = typed_array_ops::index_of(data, &scan_view, target, from)?;
    Ok(found.map_or(Value::from_i32(-1), |index| {
        Value::from_number(f64::from(index))
    }))
}

pub(super) fn ta_rindex(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    if len == 0 {
        return Ok(Value::from_i32(-1));
    }
    let start = if args.len() < 2 {
        len - 1
    } else {
        match from_end(vm, host, arg(args, 1), len)? {
            Some(start) => start,
            None => return Ok(Value::from_i32(-1)),
        }
    };
    let search = arg(args, 0);
    let (parts, valid_len) = refresh_view(vm, host, this)?;
    if search.is_undefined() {
        return Ok(if start >= valid_len && start < len {
            Value::from_number(f64::from(start))
        } else {
            Value::from_i32(-1)
        });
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

pub(super) fn ta_includes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    if len == 0 {
        return Ok(FALSE);
    }
    let from = from_start(vm, host, arg(args, 1), len)?;
    let search = arg(args, 0);
    let (parts, valid_len) = refresh_view(vm, host, this)?;
    if search.is_undefined() {
        return Ok(if from < len && valid_len < len {
            TRUE
        } else {
            FALSE
        });
    }
    let Some(target) = search_element(vm, parts.kind, search, true) else {
        return Ok(FALSE);
    };
    let scan_end = len.min(valid_len);
    if from >= scan_end {
        return Ok(FALSE);
    }
    vm.charge_work(u64::from(scan_end - from))?;
    let mut scan_view = parts.view;
    scan_view.length = scan_end;
    let data = buffer_ref(vm, parts.buf)?;
    let found = typed_array_ops::includes(data, &scan_view, target, from)?;
    Ok(if found.is_some() { TRUE } else { FALSE })
}

pub(super) fn ta_join(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    let separator = if arg(args, 0).is_undefined() {
        ",".to_owned()
    } else {
        to_text(vm, host, arg(args, 0))?
    };
    vm.charge_work(u64::from(len))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let mut out = String::new();
        for index in 0..len {
            if index > 0 {
                out.push_str(&separator);
            }
            if !has_iter_index(vm, this, index)? {
                continue;
            }
            let value = get_iter_value(vm, host, this, index)?;
            vm.root_temp(value);
            out.push_str(&to_text(vm, host, value)?);
        }
        Ok(sval(vm, &out))
    })
}
