// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ArrayBuffer, SharedArrayBuffer, and TypedArray builtins.

pub mod view;

use core::cmp::Ordering;

use super::object::define_data;
use super::typed_array_ops::{TypedArrayKind as Kind, TypedElement};
use crate::atom::Atom;
use crate::shape::PropertyFlags;
use crate::builtins::{
    FALSE, R, TRUE, arg, array_len, ctor, make_array_owned, method, set_prop, sval, to_bool,
    to_text, with_roots,
};
use crate::error::JsError;
use crate::heap::{FLAG_CALLABLE, ObjectKind};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ObjectId, Value};
use crate::vm::{NativeFnPtr, Vm, get_element, get_property};
use view::{
    TAG_AB, TAG_SAB, TAG_TA, ViewParts, ab_byte_length, ab_ctor, ab_detached, ab_is_view,
    ab_max_byte_length, ab_resizable, ab_resize, ab_slice, ab_to_fixed, ab_transfer, alloc_buffer,
    alloc_ta_filled, alloc_view, buffer_mut, buffer_ref, convert_elems, ctor_id, ctor_proto,
    define_getter, dict_proto, element_to_value, elements_equal, from_end, from_start,
    install_data_view, norm_rel, re, read_values, relative_index, resolve_ta, sab_byte_length,
    sab_ctor, sab_grow, sab_growable, sab_max_byte_length, sab_slice, search_element, ta_at,
    ta_buffer, ta_byte_length, ta_byte_offset, ta_checked, ta_ctor, ta_elems, ta_fill, ta_length,
    ta_reverse, ta_reversed, ta_slice, ta_store, tag_ctor, te, to_index, value_to_element,
};

const DETACHED: &str = "detached ArrayBuffer";

fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(
        header.kind,
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
    ) || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0)
}

fn ta_from_buffer(
    vm: &mut Vm,
    buf: ObjectId,
    args: &[Value],
    kind: Kind,
    proto: ObjectId,
) -> R<Value> {
    let data = buffer_ref(vm, buf)?;
    if data.detached {
        return Err(te(DETACHED));
    }
    let total = data.bytes.len() as u32;
    let offset = if args.get(1).is_some_and(|value| !value.is_undefined()) {
        to_index(vm, arg(args, 1))?
    } else {
        0
    };
    let size = kind.elem_size();
    if offset % size != 0 {
        return Err(re("byte offset is not aligned"));
    }
    if offset > total {
        return Err(re("byte offset is out of bounds"));
    }
    let length = if args.get(2).is_some_and(|value| !value.is_undefined()) {
        to_index(vm, arg(args, 2))?
    } else {
        (total - offset) / size
    };
    let span = length
        .checked_mul(size)
        .and_then(|span| offset.checked_add(span))
        .ok_or_else(|| re("byte length is out of bounds"))?;
    if span > total {
        return Err(re("byte length is out of bounds"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(buf));
        let view = alloc_view(vm, buf, offset, length, kind.code(), Some(proto));
        Ok(Value::from_object(view))
    })
}

fn source_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> R<u32> {
    let Some(id) = source.as_object() else {
        return Err(te("source is not an object"));
    };
    if vm.heap.kind_of(id) == ObjectKind::Array {
        return Ok(array_len(vm, id));
    }
    let atom = vm.atoms.intern("length");
    let value = get_property(vm, host, source, atom)?;
    to_index(vm, value)
}

fn collect_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    kind: Kind,
    len: u32,
) -> R<Vec<TypedElement>> {
    let mut out = Vec::with_capacity(len as usize);
    for index in 0..len {
        let key = Value::from_number(f64::from(index));
        let value = get_element(vm, host, source, key)?;
        out.push(value_to_element(vm, kind, value)?);
    }
    Ok(out)
}

fn make_typed_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    kind: Kind,
    ctor: ObjectId,
) -> R<Value> {
    let proto = ctor_proto(vm, host, ctor)?;
    let source = arg(args, 0);
    if let Some(id) = source.as_object() {
        if vm.heap.kind_of(id) == ObjectKind::ArrayBuffer {
            return ta_from_buffer(vm, id, args, kind, proto);
        }
        if let Ok(parts) = resolve_ta(vm, source) {
            if buffer_ref(vm, parts.buf)?.detached {
                return Err(te(DETACHED));
            }
            let elems = ta_elems(vm, &parts, 0, parts.view.length)?;
            let elems = convert_elems(parts.kind, kind, elems)?;
            return alloc_ta_filled(vm, kind, Some(proto), &elems);
        }
        let len = source_length(vm, host, source)?;
        let elems = collect_source(vm, host, source, kind, len)?;
        return alloc_ta_filled(vm, kind, Some(proto), &elems);
    }
    let len = if source.is_undefined() {
        0
    } else {
        to_index(vm, source)?
    };
    let byte_len = len
        .checked_mul(kind.elem_size())
        .ok_or_else(|| re("byte length is out of bounds"))?;
    with_roots(vm, |vm| {
        let ab_proto = vm.intrinsics.array_buffer_proto;
        let buf = alloc_buffer(vm, byte_len, byte_len, false, false, false, ab_proto)?;
        vm.root_temp(Value::from_object(buf));
        let view = alloc_view(vm, buf, 0, len, kind.code(), Some(proto));
        Ok(Value::from_object(view))
    })
}

macro_rules! ta_ctors {
    ($($name:ident => $kind:ident;)+) => {
        $(
            fn $name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, a: &[Value]) -> R<Value> {
                let ctor = ctor_id(vm, this, TAG_TA + Kind::$kind.code() as u64)?;
                make_typed_array(vm, host, a, Kind::$kind, ctor)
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

fn ta_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let (ctor, kind) = ta_ctor(vm, this)?;
    let proto = ctor_proto(vm, host, ctor)?;
    let source = arg(args, 0);
    let mapper = arg(args, 1);
    let has_map = !mapper.is_undefined();
    if has_map && !is_callable(vm, mapper) {
        return Err(te("map function is not callable"));
    }
    if source.is_nullish() {
        return Err(te("source is null or undefined"));
    }
    let parts = resolve_ta(vm, source).ok();
    let len = match &parts {
        Some(parts) => {
            if buffer_ref(vm, parts.buf)?.detached {
                return Err(te(DETACHED));
            }
            parts.view.length
        }
        None if source.is_object() => source_length(vm, host, source)?,
        None => 0,
    };
    with_roots(vm, |vm| {
        vm.root_temp(source);
        vm.root_temp(mapper);
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            let value = match &parts {
                Some(parts) => {
                    let data = buffer_ref(vm, parts.buf)?;
                    let element = super::typed_array_ops::get_elem(data, &parts.view, index)?
                        .ok_or_else(|| te("TypedArray view is out of bounds"))?;
                    element_to_value(vm, parts.kind, element)?
                }
                None => {
                    let key = Value::from_number(f64::from(index));
                    get_element(vm, host, source, key)?
                }
            };
            vm.root_temp(value);
            let mapped = if has_map {
                let key = Value::from_number(f64::from(index));
                vm.call_value(mapper, Value::UNDEFINED, &[value, key], host)?
            } else {
                value
            };
            out.push(value_to_element(vm, kind, mapped)?);
        }
        alloc_ta_filled(vm, kind, Some(proto), &out)
    })
}

fn ta_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let (ctor, kind) = ta_ctor(vm, this)?;
    let proto = ctor_proto(vm, host, ctor)?;
    let mut out = Vec::with_capacity(args.len());
    for &value in args {
        out.push(value_to_element(vm, kind, value)?);
    }
    alloc_ta_filled(vm, kind, Some(proto), &out)
}

fn ta_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let target = ta_checked(vm, this)?;
    let source = arg(args, 0);
    let offset = if args.get(1).is_some_and(|value| !value.is_undefined()) {
        to_index(vm, arg(args, 1))?
    } else {
        0
    };
    let parts = resolve_ta(vm, source).ok();
    if let Some(parts) = &parts
        && buffer_ref(vm, parts.buf)?.detached
    {
        return Err(te(DETACHED));
    }
    let source_len = match &parts {
        Some(parts) => parts.view.length,
        None => source_length(vm, host, source)?,
    };
    let end = offset
        .checked_add(source_len)
        .ok_or_else(|| re("source is too large"))?;
    if end > target.view.length {
        return Err(re("source is too large"));
    }
    let elems = match &parts {
        Some(parts) => {
            let raw = ta_elems(vm, parts, 0, source_len)?;
            convert_elems(parts.kind, target.kind, raw)?
        }
        None => collect_source(vm, host, source, target.kind, source_len)?,
    };
    ta_store(vm, &target, offset, &elems)?;
    Ok(Value::UNDEFINED)
}

fn ta_subarray(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let start = norm_rel(vm, arg(args, 0), len, 0)?;
    let end = norm_rel(vm, arg(args, 1), len, len)?.max(start);
    let byte_offset = parts.view.byte_offset + start * parts.kind.elem_size();
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(parts.buf));
        let view = alloc_view(
            vm,
            parts.buf,
            byte_offset,
            end - start,
            parts.kind.code(),
            parts.proto,
        );
        Ok(Value::from_object(view))
    })
}

fn ta_copyin(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let target = norm_rel(vm, arg(args, 0), len, 0)?;
    let start = norm_rel(vm, arg(args, 1), len, 0)?;
    let end = norm_rel(vm, arg(args, 2), len, len)?;
    if start < end && target < len {
        let count = (end - start).min(len - target);
        let data = buffer_mut(vm, parts.buf)?;
        super::typed_array_ops::copy_within(data, &parts.view, start, target, count)?;
    }
    Ok(this)
}

fn sort_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &mut [Value],
    comparator: Value,
) -> R<()> {
    let mut error: Option<JsError> = None;
    values.sort_by(|left, right| {
        if error.is_some() {
            return Ordering::Equal;
        }
        let result = vm.call_value(comparator, Value::UNDEFINED, &[*left, *right], host);
        let Ok(value) = result else {
            error = result.err();
            return Ordering::Equal;
        };
        match crate::builtins::to_num(vm, value) {
            Ok(number) if number < 0.0 => Ordering::Less,
            Ok(number) if number > 0.0 => Ordering::Greater,
            Ok(_) => Ordering::Equal,
            Err(failure) => {
                error = Some(failure);
                Ordering::Equal
            }
        }
    });
    match error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn convert_values(vm: &mut Vm, kind: Kind, values: &[Value]) -> R<Vec<TypedElement>> {
    let mut out = Vec::with_capacity(values.len());
    for &value in values {
        out.push(value_to_element(vm, kind, value)?);
    }
    Ok(out)
}

fn ta_sort(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let comparator = arg(args, 0);
    if comparator.is_undefined() {
        super::typed_array_ops::sort_numeric(buffer_mut(vm, parts.buf)?, &parts.view)?;
        return Ok(this);
    }
    if !is_callable(vm, comparator) {
        return Err(te("comparator is not callable"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let mut values = read_values(vm, &parts)?;
        sort_values(vm, host, &mut values, comparator)?;
        let out = convert_values(vm, parts.kind, &values)?;
        ta_store(vm, &parts, 0, &out)?;
        Ok(this)
    })
}

fn ta_to_sorted(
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
        super::typed_array_ops::sort_numeric(buffer_mut(vm, next.buf)?, &next.view)?;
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
        let out = convert_values(vm, parts.kind, &values)?;
        alloc_ta_filled(vm, parts.kind, parts.proto, &out)
    })
}

fn ta_with(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let len = parts.view.length;
    let index =
        relative_index(vm, arg(args, 0), len)?.ok_or_else(|| re("index is out of range"))?;
    let element = value_to_element(vm, parts.kind, arg(args, 1))?;
    let mut elems = ta_elems(vm, &parts, 0, len)?;
    elems[index as usize] = element;
    alloc_ta_filled(vm, parts.kind, parts.proto, &elems)
}

fn ta_index_of(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let Some(search) = search_element(vm, parts.kind, arg(args, 0)) else {
        return Ok(Value::from_i32(-1));
    };
    let from = from_start(vm, arg(args, 1), parts.view.length)?;
    let data = buffer_ref(vm, parts.buf)?;
    let found = super::typed_array_ops::index_of(data, &parts.view, search, from)?;
    Ok(Value::from_i32(found.map_or(-1, |index| index as i32)))
}

fn ta_rindex(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let Some(search) = search_element(vm, parts.kind, arg(args, 0)) else {
        return Ok(Value::from_i32(-1));
    };
    let Some(start) = from_end(vm, arg(args, 1), parts.view.length)? else {
        return Ok(Value::from_i32(-1));
    };
    let data = buffer_ref(vm, parts.buf)?;
    for index in (0..=start).rev() {
        let element = super::typed_array_ops::get_elem(data, &parts.view, index)?
            .ok_or_else(|| te("TypedArray view is out of bounds"))?;
        if elements_equal(element, search, false) {
            return Ok(Value::from_i32(index as i32));
        }
    }
    Ok(Value::from_i32(-1))
}

fn ta_includes(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let Some(search) = search_element(vm, parts.kind, arg(args, 0)) else {
        return Ok(FALSE);
    };
    let from = from_start(vm, arg(args, 1), parts.view.length)?;
    let data = buffer_ref(vm, parts.buf)?;
    let found = super::typed_array_ops::includes(data, &parts.view, search, from)?;
    Ok(if found.is_some() { TRUE } else { FALSE })
}

fn ta_join(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let separator = if arg(args, 0).is_undefined() {
        ",".to_owned()
    } else {
        to_text(vm, arg(args, 0))?
    };
    let elems = ta_elems(vm, &parts, 0, parts.view.length)?;
    let mut out = String::new();
    for (index, element) in elems.into_iter().enumerate() {
        if index > 0 {
            out.push_str(&separator);
        }
        let value = element_to_value(vm, parts.kind, element)?;
        out.push_str(&to_text(vm, value)?);
    }
    Ok(sval(vm, &out))
}

fn ta_keys(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let len = ta_checked(vm, this)?.view.length;
    let keys = (0..len)
        .map(|index| Value::from_number(f64::from(index)))
        .collect();
    make_array_owned(vm, keys)
}

fn ta_values(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    with_roots(vm, |vm| {
        let values = read_values(vm, &parts)?;
        make_array_owned(vm, values)
    })
}

fn ta_entries(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, this: Value, _: &[Value]) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    with_roots(vm, |vm| {
        let values = read_values(vm, &parts)?;
        let mut entries = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            let key = Value::from_number(f64::from(index as u32));
            let pair = make_array_owned(vm, vec![key, value])?;
            vm.root_temp(pair);
            entries.push(pair);
        }
        make_array_owned(vm, entries)
    })
}

#[derive(Clone, Copy)]
enum CbMode {
    Map,
    Filter,
    ForEach,
    Every,
    Some,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    Reduce,
    ReduceRight,
}

fn run_reduce(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: Vec<Value>,
    this: Value,
    callback: Value,
    args: &[Value],
    reverse: bool,
) -> R<Value> {
    let count = values.len();
    let has_init = args.len() > 1;
    let mut acc = if has_init {
        let init = arg(args, 1);
        vm.root_temp(init);
        init
    } else {
        if count == 0 {
            return Err(te("Reduce of empty typed array with no initial value"));
        }
        values[if reverse { count - 1 } else { 0 }]
    };
    let skip = if has_init { 0 } else { 1 };
    let indices: Box<dyn Iterator<Item = usize>> = if reverse {
        Box::new((0..count).rev().skip(skip))
    } else {
        Box::new((0..count).skip(skip))
    };
    for index in indices {
        let key = Value::from_number(f64::from(index as u32));
        let call_args = [acc, values[index], key, this];
        let next = vm.call_value(callback, Value::UNDEFINED, &call_args, host)?;
        vm.root_temp(next);
        acc = next;
    }
    Ok(acc)
}

#[allow(clippy::too_many_arguments)]
fn run_iter_cb(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mode: CbMode,
    parts: &ViewParts,
    values: Vec<Value>,
    this: Value,
    callback: Value,
    this_arg: Value,
) -> R<Value> {
    let reverse = matches!(mode, CbMode::FindLast | CbMode::FindLastIndex);
    let mut results = Vec::new();
    let indices: Box<dyn Iterator<Item = usize>> = if reverse {
        Box::new((0..values.len()).rev())
    } else {
        Box::new(0..values.len())
    };
    for index in indices {
        let value = values[index];
        let key = Value::from_number(f64::from(index as u32));
        let call_args = [value, key, this];
        let result = vm.call_value(callback, this_arg, &call_args, host)?;
        match mode {
            CbMode::Map => results.push(value_to_element(vm, parts.kind, result)?),
            CbMode::Filter => {
                if to_bool(vm, result) {
                    results.push(value_to_element(vm, parts.kind, value)?);
                }
            }
            CbMode::ForEach => {}
            CbMode::Every if !to_bool(vm, result) => return Ok(FALSE),
            CbMode::Some if to_bool(vm, result) => return Ok(TRUE),
            CbMode::Find | CbMode::FindLast if to_bool(vm, result) => return Ok(value),
            CbMode::FindIndex | CbMode::FindLastIndex if to_bool(vm, result) => {
                return Ok(Value::from_number(f64::from(index as u32)));
            }
            _ => {}
        }
    }
    match mode {
        CbMode::Map | CbMode::Filter => alloc_ta_filled(vm, parts.kind, parts.proto, &results),
        CbMode::ForEach | CbMode::Find | CbMode::FindLast => Ok(Value::UNDEFINED),
        CbMode::Every => Ok(TRUE),
        CbMode::Some => Ok(FALSE),
        CbMode::FindIndex | CbMode::FindLastIndex => Ok(Value::from_i32(-1)),
        CbMode::Reduce | CbMode::ReduceRight => unreachable!(),
    }
}

fn ta_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    mode: CbMode,
) -> R<Value> {
    let parts = ta_checked(vm, this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(te("callback is not callable"));
    }
    let reduce = matches!(mode, CbMode::Reduce | CbMode::ReduceRight);
    let this_arg = if reduce {
        Value::UNDEFINED
    } else {
        arg(args, 1)
    };
    let elems = ta_elems(vm, &parts, 0, parts.view.length)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(callback);
        vm.root_temp(this_arg);
        let mut values = Vec::with_capacity(elems.len());
        for element in elems {
            let value = element_to_value(vm, parts.kind, element)?;
            vm.root_temp(value);
            values.push(value);
        }
        let reverse = matches!(mode, CbMode::ReduceRight);
        if reduce {
            return run_reduce(vm, host, values, this, callback, args, reverse);
        }
        run_iter_cb(vm, host, mode, &parts, values, this, callback, this_arg)
    })
}

macro_rules! ta_callbacks {
    ($($name:ident => $mode:ident;)+) => {
        $(
            fn $name(vm: &mut Vm, h: &mut dyn HostHooks<Vm>, t: Value, a: &[Value]) -> R<Value> {
                ta_callback(vm, h, t, a, CbMode::$mode)
            }
        )+
    };
}

ta_callbacks! {
    ta_map => Map;
    ta_filter => Filter;
    ta_for_each => ForEach;
    ta_every => Every;
    ta_some => Some;
    ta_find => Find;
    ta_find_index => FindIndex;
    ta_find_last => FindLast;
    ta_find_last_index => FindLastIndex;
    ta_reduce => Reduce;
    ta_reduce_right => ReduceRight;
}

fn tag_proto(vm: &mut Vm, proto: ObjectId, name: &str) {
    let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, name);
    let _ = define_data(vm, proto, atom, tag, PropertyFlags::CONFIGURABLE);
}

fn install_ta_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    kind: Kind,
    func: NativeFnPtr,
    ta_proto: ObjectId,
) -> ObjectId {
    let proto = dict_proto(vm, Some(ta_proto));
    tag_proto(vm, proto, name);
    let size = Value::from_i32(kind.elem_size() as i32);
    set_prop(
        vm,
        host,
        Value::from_object(proto),
        "BYTES_PER_ELEMENT",
        size,
    );
    let ctor_value = ctor(vm, host, name, func, Some(proto));
    tag_ctor(vm, ctor_value, TAG_TA + u64::from(kind.code()));
    set_prop(vm, host, ctor_value, "BYTES_PER_ELEMENT", size);
    method(vm, host, ctor_value, "from", ta_from);
    method(vm, host, ctor_value, "of", ta_of);
    proto
}

/// Installs ArrayBuffer, SharedArrayBuffer, DataView, and all TypedArrays.
pub fn install_typed_array_builtins(vm: &mut Vm, realm: &mut Realm) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = vm.intrinsics.object_proto;

    let ab_proto = dict_proto(vm, object_proto);
    tag_proto(vm, ab_proto, "ArrayBuffer");
    let ab_value = Value::from_object(ab_proto);
    define_getter(vm, ab_proto, "byteLength", ab_byte_length);
    define_getter(vm, ab_proto, "maxByteLength", ab_max_byte_length);
    define_getter(vm, ab_proto, "resizable", ab_resizable);
    define_getter(vm, ab_proto, "detached", ab_detached);
    method(vm, &mut host, ab_value, "slice", ab_slice);
    method(vm, &mut host, ab_value, "resize", ab_resize);
    method(vm, &mut host, ab_value, "transfer", ab_transfer);
    method(
        vm,
        &mut host,
        ab_value,
        "transferToFixedLength",
        ab_to_fixed,
    );
    let ab_ctor_value = ctor(vm, &mut host, "ArrayBuffer", ab_ctor, Some(ab_proto));
    tag_ctor(vm, ab_ctor_value, TAG_AB);
    method(vm, &mut host, ab_ctor_value, "isView", ab_is_view);

    let sab_proto = dict_proto(vm, object_proto);
    tag_proto(vm, sab_proto, "SharedArrayBuffer");
    let sab_value = Value::from_object(sab_proto);
    define_getter(vm, sab_proto, "byteLength", sab_byte_length);
    define_getter(vm, sab_proto, "maxByteLength", sab_max_byte_length);
    define_getter(vm, sab_proto, "growable", sab_growable);
    method(vm, &mut host, sab_value, "slice", sab_slice);
    method(vm, &mut host, sab_value, "grow", sab_grow);
    let sab_ctor_value = ctor(
        vm,
        &mut host,
        "SharedArrayBuffer",
        sab_ctor,
        Some(sab_proto),
    );
    tag_ctor(vm, sab_ctor_value, TAG_SAB);

    let ta_proto = dict_proto(vm, object_proto);
    let ta_value = Value::from_object(ta_proto);
    define_getter(vm, ta_proto, "buffer", ta_buffer);
    define_getter(vm, ta_proto, "byteLength", ta_byte_length);
    define_getter(vm, ta_proto, "byteOffset", ta_byte_offset);
    define_getter(vm, ta_proto, "length", ta_length);
    let methods: [(&str, NativeFnPtr); 29] = [
        ("at", ta_at),
        ("set", ta_set),
        ("subarray", ta_subarray),
        ("slice", ta_slice),
        ("fill", ta_fill),
        ("copyWithin", ta_copyin),
        ("reverse", ta_reverse),
        ("sort", ta_sort),
        ("indexOf", ta_index_of),
        ("lastIndexOf", ta_rindex),
        ("includes", ta_includes),
        ("join", ta_join),
        ("map", ta_map),
        ("filter", ta_filter),
        ("reduce", ta_reduce),
        ("reduceRight", ta_reduce_right),
        ("forEach", ta_for_each),
        ("every", ta_every),
        ("some", ta_some),
        ("find", ta_find),
        ("findIndex", ta_find_index),
        ("findLast", ta_find_last),
        ("findLastIndex", ta_find_last_index),
        ("toReversed", ta_reversed),
        ("toSorted", ta_to_sorted),
        ("with", ta_with),
        ("keys", ta_keys),
        ("values", ta_values),
        ("entries", ta_entries),
    ];
    for (name, func) in methods {
        method(vm, &mut host, ta_value, name, func);
    }

    let specs: [(&str, Kind, NativeFnPtr); 12] = [
        ("Int8Array", Kind::Int8, int8_array_ctor),
        ("Uint8Array", Kind::Uint8, uint8_array_ctor),
        (
            "Uint8ClampedArray",
            Kind::Uint8Clamped,
            uint8_clamped_array_ctor,
        ),
        ("Int16Array", Kind::Int16, int16_array_ctor),
        ("Uint16Array", Kind::Uint16, uint16_array_ctor),
        ("Int32Array", Kind::Int32, int32_array_ctor),
        ("Uint32Array", Kind::Uint32, uint32_array_ctor),
        ("Float16Array", Kind::Float16, float16_array_ctor),
        ("Float32Array", Kind::Float32, float32_array_ctor),
        ("Float64Array", Kind::Float64, float64_array_ctor),
        ("BigInt64Array", Kind::BigInt64, big_int64_array_ctor),
        ("BigUint64Array", Kind::BigUint64, big_uint64_array_ctor),
    ];
    let mut protos = [None; 12];
    for (name, kind, func) in specs {
        let proto = install_ta_ctor(vm, &mut host, name, kind, func, ta_proto);
        protos[kind.code() as usize] = Some(proto);
    }

    let dv_proto = install_data_view(vm, &mut host, object_proto);
    tag_proto(vm, dv_proto, "DataView");
    let mut intrinsics = realm.intrinsics;
    intrinsics.array_buffer_proto = Some(ab_proto);
    intrinsics.typed_array_proto = Some(ta_proto);
    intrinsics.uint8_array_proto = protos[Kind::Uint8.code() as usize];
    intrinsics.uint32_array_proto = protos[Kind::Uint32.code() as usize];
    intrinsics.int32_array_proto = protos[Kind::Int32.code() as usize];
    intrinsics.float64_array_proto = protos[Kind::Float64.code() as usize];
    intrinsics.data_view_proto = Some(dv_proto);
    realm.intrinsics = intrinsics;
    vm.intrinsics = intrinsics;
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    fn check(src: &str, expected: &str) {
        let got = crate::eval_fresh(src).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(got, expected);
    }

    fn failure(src: &str) -> ErrorKind {
        crate::eval_fresh(src).expect_err("expected error").kind
    }

    #[test]
    fn all_twelve_typed_array_kinds_construct_and_expose_statics() {
        let specs = [
            ("Int8Array", 1),
            ("Uint8Array", 1),
            ("Uint8ClampedArray", 1),
            ("Int16Array", 2),
            ("Uint16Array", 2),
            ("Int32Array", 4),
            ("Uint32Array", 4),
            ("Float16Array", 2),
            ("Float32Array", 4),
            ("Float64Array", 8),
        ];
        for (name, size) in specs {
            let src = format!(
                "var a = new {name}([1, 2, 3]); var b = {name}.from([4, 5]); \
                 var c = {name}.of(6, 7); [a.length, a.byteLength, a.BYTES_PER_ELEMENT, \
                 {name}.BYTES_PER_ELEMENT, a.at(0), a.at(-1), a.join('-'), b.at(1), \
                 c.at(0), a.slice(1).at(0), a.indexOf(2), a.includes(3)].join(',')"
            );
            let expected = format!("3,{},{size},{size},1,3,1-2-3,5,6,2,1,true", 3 * size);
            check(&src, &expected);
        }
        for name in ["BigInt64Array", "BigUint64Array"] {
            let src = format!(
                "var a = new {name}([1n, 2n, 3n]); var b = {name}.from([4n, 5n]); \
                 var c = {name}.of(6n, 7n); [a.length, a.byteLength, a.at(0), a.at(-1), \
                 a.join('-'), b.at(1), c.at(0), a.indexOf(2n), a.includes(3n)].join(',')"
            );
            check(&src, "3,24,1,3,1-2-3,5,6,1,true");
        }
    }

    #[test]
    fn clamped_float16_and_typed_array_methods_work() {
        check(
            "new Uint8ClampedArray([0.5, 1.5, 2.5, 300, -5, NaN]).join(',')",
            "0,2,2,255,0,0",
        );
        check(
            "var a = new Float16Array([1.5, -2, 65504]); \
             [a.byteLength, a.at(0), a.at(1), a.at(2), a.BYTES_PER_ELEMENT].join(',')",
            "6,1.5,-2,65504,2",
        );
        let src = "var a = new Int16Array([5, 2, 8, 1]); \
             var arr = []; a.forEach(function(x){ arr.push(x * 2); }); \
             var v = [a.map(function(x){ return x + 1; }).join('-'), \
             a.filter(function(x){ return x > 2; }).join('-'), \
             a.reduce(function(acc, x){ return acc + x; }, 0), \
             a.reduceRight(function(acc, x){ return acc * 10 + x; }, 0), \
             a.every(function(x){ return x > 0; }), a.some(function(x){ return x === 8; }), \
             a.find(function(x){ return x === 8; }), a.findIndex(function(x){ return x === 8; }), \
             a.findLast(function(x){ return x > 2; }), \
             a.findLastIndex(function(x){ return x > 2; }), \
             a.toSorted().join('-'), a.toReversed().join('-'), a.with(1, 9).join('-'), \
             a.keys().join(','), a.values().join(','), arr.join('.')]; v.join('|')";
        check(
            src,
            "6-3-9-2|5-8|16|1825|true|true|8|2|8|2|1-2-5-8|1-8-2-5|5-9-8-1|0,1,2,3|5,2,8,1|10.4.16.2",
        );
        check(
            "var a = new Uint8Array([3, 1, 2]); a.sort(); a.fill(9, 1, 2); \
             a.copyWithin(1, 2, 3); a.reverse(); a.set([7, 8], 1); \
             [a.join(','), a.indexOf(8), a.lastIndexOf(3), a.includes(7)].join('|')",
            "3,7,8|2|0|true",
        );
        check(
            "var f = new Float64Array([NaN, 1, 2, 1]); \
             [f.indexOf(1), f.lastIndexOf(1), f.includes(NaN), f.indexOf(NaN)].join(',')",
            "1,3,true,-1",
        );
    }

    #[test]
    fn subarray_and_set_handle_aliasing() {
        check(
            "var a = new Uint8Array([1, 2, 3, 4]); a.set(a.subarray(0, 2), 2); a.join(',')",
            "1,2,1,2",
        );
        check(
            "var b = new Uint8Array(4); var s = b.subarray(1, 3); s.set([8, 9], 0); \
             [b.join(','), s.buffer === b.buffer, b.byteLength, s.byteOffset, \
             s.byteLength].join('|')",
            "0,8,9,0|true|4|1|2",
        );
    }

    #[test]
    fn data_view_reads_and_writes_both_endian_orders() {
        let src = "var b = new ArrayBuffer(56); var v = new DataView(b, 4, 48); \
             v.setUint16(0, 4660); v.setUint16(2, 4660, true); \
             v.setInt32(4, -2); v.setUint32(8, 4294967295, true); \
             v.setFloat16(12, 1.5); v.setFloat32(16, -2.5, true); \
             v.setFloat64(24, -0.0); v.setBigInt64(32, -2n, true); \
             v.setBigUint64(40, 18446744073709551615n); \
             [v.getUint8(0), v.getUint8(1), v.getUint8(2), v.getUint8(3), \
             v.getUint16(0), v.getUint16(2, true), v.getInt32(4), v.getUint32(8, true), \
             v.getFloat16(12), v.getFloat32(16, true), v.getUint8(24), \
             v.getFloat64(24) === 0 ? 'zero' : 'other', \
             v.getBigInt64(32, true), v.getBigUint64(40), v.byteLength, v.byteOffset, \
             v.buffer === b].join('|')";
        let expected = "18|52|52|18|4660|4660|-2|4294967295|1.5|-2.5|128|zero|-2|\
                        18446744073709551615|48|4|true";
        check(src, expected);
    }

    #[test]
    fn array_buffer_and_shared_array_buffer_lifecycle() {
        let src = "var b = new ArrayBuffer(4, { maxByteLength: 8 }); b.resize(6); \
             var s = b.slice(1, 4); var t = b.transfer(3); \
             [b.detached, b.byteLength, t.byteLength, t.resizable, t.maxByteLength, \
             new Uint8Array(t).length, new Uint8Array(s).length, \
             ArrayBuffer.isView(new Uint8Array(1)), ArrayBuffer.isView(new DataView(t)), \
             ArrayBuffer.isView(t)].join(',')";
        check(src, "true,0,3,true,8,3,3,true,true,false");
        let src = "var s = new SharedArrayBuffer(4, { maxByteLength: 8 }); s.grow(6); \
             var c = s.slice(1, 3); var d = s.slice(1, 3); \
             [s.byteLength, s.maxByteLength, s.growable, c.byteLength, c.growable, \
             c instanceof SharedArrayBuffer, d instanceof SharedArrayBuffer].join(',')";
        check(src, "6,8,true,2,false,true,true");
        check(
            "var b = new ArrayBuffer(4); var r = new Uint16Array(b); \
             [b.byteLength, r.byteOffset, r.byteLength, r.buffer === b].join(',')",
            "4,0,4,true",
        );
    }

    #[test]
    fn detached_buffers_reject_view_operations_with_type_error() {
        let bases = [
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); b.transfer(); ",
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); b.transfer(); ",
            "var b = new ArrayBuffer(8); var d = new DataView(b); b.transfer(); ",
            "var b = new ArrayBuffer(8); var d = new DataView(b); b.transfer(); ",
        ];
        let tails = ["a.at(0)", "a.slice(0)", "d.getInt8(0)", "d.byteLength"];
        for index in 0..bases.len() {
            let src = format!("{}{}", bases[index], tails[index]);
            assert_eq!(failure(&src), ErrorKind::TypeError);
        }
        check(
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); b.transfer(); \
             [b.detached, b.byteLength, a.byteLength].join(',')",
            "true,0,0",
        );
    }
}
