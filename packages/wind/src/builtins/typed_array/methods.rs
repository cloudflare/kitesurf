// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! TypedArray constructors, conversions, and prototype method implementations.

use core::cmp::Ordering;

pub(super) use super::construct::{make_typed_array, make_typed_array_proto};

use super::bytes::{copy_view_as, load_element, store_bytes, store_element};
use super::view::{
    TAG_TA, alloc_ta_filled, alloc_view, alloc_view_tracked, buffer_byte_len, buffer_is_immutable,
    buffer_meta, buffer_mut, buffer_ref, ctor_id, element_to_value, external_buffer_handle,
    from_end, from_start, norm_rel, re, read_values, resolve_ta, sync_external_buffer,
    sync_view_buffer, ta_checked, ta_checked_write, ta_elems, te, to_index, to_typed_array_length,
    to_length, value_to_element,
};
use super::{DETACHED, callback_this, kind_name};
use crate::atom::Atom;
use crate::builtins::symbol::{SYMBOL_ITERATOR, SYMBOL_SPECIES};
use crate::builtins::typed_array_ops::{self, TypedArrayKind as Kind, TypedElement};
use crate::builtins::{FALSE, R, TRUE, arg, array_len, number_ops, sval, to_bool, to_text, with_roots};
use crate::builtins::to_num;
use crate::heap::{FLAG_CALLABLE, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, construct_value_inner, get_element, get_property};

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
    let atom = vm.atoms.intern("length");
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
        let key = Value::from_number(f64::from(index));
        let value = get_element(vm, host, source, key)?;
        out.push(value_to_element(vm, host, kind, value)?);
    }
    Ok(out)
}

fn close_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value) {
    let return_atom = vm.atoms.intern("return");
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
        let next_atom = vm.atoms.intern("next");
        let next = get_property(vm, host, iterator, next_atom)?;
        if !is_callable(vm, next) {
            return Err(te("iterator next is not a function"));
        }
        vm.root_temp(next);
        let done_atom = vm.atoms.intern("done");
        let value_atom = vm.atoms.intern("value");
        let mut values = Vec::new();
        let mut finished = false;
        let result = (|| {
            loop {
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

fn is_constructor(vm: &Vm, value: Value) -> bool {
    let Some(mut id) = value.as_object() else {
        return false;
    };
    loop {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
            let Some(data) = vm.heap.proxies.get_raw(header.payload as u32) else {
                return false;
            };
            if data.revoked {
                return false;
            }
            let Some(target) = data.target.as_object() else {
                return false;
            };
            id = target;
            continue;
        }
        return match header.kind {
            ObjectKind::Closure => true,
            ObjectKind::NativeFn => {
                header.flags & crate::heap::FLAG_CTOR != 0
                    && header.flags & crate::builtins::FLAG_NON_CONSTRUCTIBLE == 0
            }
            ObjectKind::Host => header.flags & FLAG_CALLABLE != 0,
            _ => false,
        };
    }
}

fn default_ta_ctor(vm: &mut Vm, kind: Kind) -> R<Value> {
    let atom = vm.atoms.intern(kind_name(kind));
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .filter(|value| is_constructor(vm, *value))
        .ok_or_else(|| te("missing TypedArray constructor"))
}

fn species_constructor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    default: Value,
) -> R<Value> {
    let ctor_atom = vm.atoms.intern("constructor");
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
    if !is_constructor(vm, species) {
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
    let atom = vm.atoms.intern("prototype");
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
    if !is_constructor(vm, this) {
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
    if !is_constructor(vm, this) {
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
    let atom = vm.atoms.intern("length");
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
    ta_checked(vm, this)?;
    if start < end && target < len {
        let count = (end - start).min(len - target);
        let reverse = start < target && target < start + count;
        with_roots(vm, |vm| {
            vm.root_temp(this);
            for step in 0..count {
                let k = if reverse { count - 1 - step } else { step };
                let from = start + k;
                if !has_iter_index(vm, this, from)? {
                    continue;
                }
                let value = get_iter_value(vm, host, this, from)?;
                let element = value_to_element(vm, host, parts.kind, value)?;
                store_current(vm, this, target + k, element)?;
            }
            Ok(())
        })?;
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
        let result = alloc_ta_filled(vm, parts.kind, parts.proto, &elems)?;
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
        alloc_ta_filled(vm, parts.kind, parts.proto, &out)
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
        alloc_ta_filled(vm, parts.kind, parts.proto, &elems)
    })
}

fn values_equal(vm: &Vm, left: Value, right: Value, same_zero: bool) -> bool {
    if left.is_undefined() || right.is_undefined() {
        return left.is_undefined() && right.is_undefined();
    }
    if let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) {
        return a == b || (same_zero && a.is_nan() && b.is_nan());
    }
    if let (Some(la), Some(lb)) = (left.as_bigint(), right.as_bigint()) {
        return vm.heap.bigint(la) == vm.heap.bigint(lb);
    }
    false
}

pub(super) fn has_iter_index(vm: &mut Vm, this: Value, index: u32) -> R<bool> {
    let Ok(parts) = resolve_ta(vm, this) else {
        return Ok(false);
    };
    let data = buffer_ref(vm, parts.buf)?;
    Ok(!data.detached && !parts.oob && index < parts.view.length)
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
    for index in from..len {
        if has_iter_index(vm, this, index)? {
            let value = get_iter_value(vm, host, this, index)?;
            if values_equal(vm, value, search, false) {
                return Ok(Value::from_number(f64::from(index)));
            }
        }
    }
    Ok(Value::from_i32(-1))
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
    for index in (0..=start).rev() {
        if has_iter_index(vm, this, index)? {
            let value = get_iter_value(vm, host, this, index)?;
            if values_equal(vm, value, search, false) {
                return Ok(Value::from_number(f64::from(index)));
            }
        }
    }
    Ok(Value::from_i32(-1))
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
    for index in from..len {
        let value = get_iter_value(vm, host, this, index)?;
        if values_equal(vm, value, search, true) {
            return Ok(TRUE);
        }
    }
    Ok(FALSE)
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
