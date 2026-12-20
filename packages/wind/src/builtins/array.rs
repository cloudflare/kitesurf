// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 `Array` constructor and `Array.prototype` builtins.

mod extra;
mod ops;

use super::array_ops;
use super::{
    FALSE, R, TRUE, alloc_proto, arg, array_len, array_with_len, ctor, ensure_elements, err,
    fresh_object, make_array, make_array_owned, method, normalize_index, to_bool, to_num,
    with_roots,
};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ElementsKind, FLAG_CALLABLE, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ElementsId, ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{
    Vm, delete_property, get_element, get_property, has_property, set_element, set_property,
};

const SYMBOL_CONCAT_SPREADABLE: SymbolId = SymbolId(2);
const SYMBOL_ITERATOR: SymbolId = SymbolId(3);
const ITER_PROTO_SLOT: SymbolId = SymbolId(28);
const ITER_TARGET_SLOT: SymbolId = SymbolId(29);
const ITER_INDEX_SLOT: SymbolId = SymbolId(30);
const ITER_KIND_SLOT: SymbolId = SymbolId(31);
const CALLBACK_ERROR: &str = "callback is not a function";

struct InstallHost;

impl HostHooks<Vm> for InstallHost {}

/// Installs all `Array` and `Array.prototype` builtins into the realm.
pub fn install_array_builtins(vm: &mut Vm, realm: &mut Realm) {
    let mut host = InstallHost;
    let object_proto = realm.intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let array_proto = match realm.intrinsics.array_proto.or(vm.intrinsics.array_proto) {
        Some(proto) => proto,
        None => {
            let proto = alloc_proto(vm, object_proto);
            realm.intrinsics.array_proto = Some(proto);
            vm.intrinsics.array_proto = Some(proto);
            proto
        }
    };
    vm.intrinsics.array_proto = Some(array_proto);
    let base = vm.enter_roots();
    install_array(vm, &mut host, array_proto, object_proto);
    vm.exit_roots(base);
}

fn install_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array_proto: ObjectId,
    object_proto: Option<ObjectId>,
) {
    let array_atom = vm.atoms.intern("Array");
    let ctor_value = match vm.global_binding(array_atom) {
        Some(binding) if binding.defined && binding.value.is_object() => binding.value,
        _ => ctor(vm, host, "Array", array_ctor, Some(array_proto)),
    };
    method(vm, host, ctor_value, "isArray", array_is_array);
    method(vm, host, ctor_value, "from", array_from);
    method(vm, host, ctor_value, "of", array_of);

    let proto_value = Value::from_object(array_proto);
    method(vm, host, proto_value, "push", array_push);
    method(vm, host, proto_value, "pop", array_pop);
    method(vm, host, proto_value, "shift", array_shift);
    method(vm, host, proto_value, "unshift", array_unshift);
    method(vm, host, proto_value, "reverse", array_reverse);
    method(vm, host, proto_value, "sort", ops::sort);
    method(vm, host, proto_value, "splice", ops::splice);
    method(vm, host, proto_value, "fill", array_fill);
    method(vm, host, proto_value, "copyWithin", array_copy_within);

    let iterator_atom = symbol_property_atom(vm, host, "iterator", SYMBOL_ITERATOR.0);
    extra::install_extra(vm, host, array_proto, object_proto, iterator_atom);
}

pub(super) fn symbol_property_atom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    fallback: u32,
) -> Atom {
    let fallback_atom = Atom::from_symbol(SymbolId(fallback));
    let symbol_atom = vm.atoms.intern("Symbol");
    let Some(binding) = vm.global_binding(symbol_atom) else {
        return fallback_atom;
    };
    if !binding.value.is_object() {
        return fallback_atom;
    }
    let prop = vm.atoms.intern(name);
    match get_property(vm, host, binding.value, prop) {
        Ok(value) => value.as_symbol().map_or(fallback_atom, Atom::from_symbol),
        Err(_) => fallback_atom,
    }
}

fn array_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.len() == 1
        && let Some(number) = args[0].as_f64()
    {
        if !number.is_finite()
            || number < 0.0
            || number.fract() != 0.0
            || number > f64::from(u32::MAX)
        {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        return array_with_len(vm, number as u32);
    }
    make_array(vm, args)
}

fn array_is_array(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let is_array = is_array_value(vm, arg(args, 0))?;
    Ok(if is_array { TRUE } else { FALSE })
}

/// ECMA-262 7.2.2 `IsArray`, unwrapping live proxy targets and rejecting revoked proxies.
fn is_array_value(vm: &Vm, value: Value) -> R<bool> {
    let Some(mut id) = value.as_object() else {
        return Ok(false);
    };
    loop {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
            let Some(data) = vm.heap.proxies.get_raw(header.payload as u32) else {
                return Err(err(ErrorKind::TypeError, "invalid proxy object"));
            };
            if data.revoked {
                return Err(err(
                    ErrorKind::TypeError,
                    "Cannot perform 'isArray' on a proxy that has been revoked",
                ));
            }
            let Some(target) = data.target.as_object() else {
                return Err(err(ErrorKind::TypeError, "invalid proxy target"));
            };
            id = target;
            continue;
        }
        return Ok(header.kind == ObjectKind::Array);
    }
}

fn array_of(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    make_array(vm, args)
}

fn array_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let items = arg(args, 0);
    if items.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Array.from requires an array-like or iterable object",
        ));
    }
    let mapfn = arg(args, 1);
    if !mapfn.is_undefined() && !is_callable(vm, mapfn) {
        return Err(err(
            ErrorKind::TypeError,
            "Array.from mapfn is not callable",
        ));
    }
    let this_arg = arg(args, 2);
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        let iterator_atom = symbol_property_atom(vm, host, "iterator", SYMBOL_ITERATOR.0);
        let method = get_property(vm, host, items, iterator_atom)?;
        if is_callable(vm, method) {
            let iterator = vm.call_value(method, items, &[], host)?;
            vm.root_temp(iterator);
            return from_iterable(vm, host, iterator, mapfn, this_arg);
        }
        from_array_like(vm, host, items, mapfn, this_arg)
    })
}

fn from_iterable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    mapfn: Value,
    this_arg: Value,
) -> R<Value> {
    if !iterator.is_object() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    let next_atom = vm.atoms.intern("next");
    let next = get_property(vm, host, iterator, next_atom)?;
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    vm.root_temp(next);
    let done_atom = vm.atoms.intern("done");
    let value_atom = vm.atoms.intern("value");
    let mut values: Vec<Value> = Vec::new();
    let mut index = 0u32;
    loop {
        let step = vm.call_value(next, iterator, &[], host)?;
        if !step.is_object() {
            return Err(err(
                ErrorKind::TypeError,
                "iterator result is not an object",
            ));
        }
        vm.root_temp(step);
        let done = get_property(vm, host, step, done_atom)?;
        if to_bool(vm, done) {
            return make_array_owned(vm, values);
        }
        let value = get_property(vm, host, step, value_atom)?;
        vm.root_temp(value);
        let mapped = map_argument(vm, host, mapfn, this_arg, value, index)?;
        vm.root_temp(mapped);
        values.push(mapped);
        index = index
            .checked_add(1)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid array length"))?;
    }
}

fn from_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    mapfn: Value,
    this_arg: Value,
) -> R<Value> {
    let len = length_of(vm, host, items)?;
    let mut values: Vec<Value> = Vec::new();
    for index in 0..len {
        let value = get_at(vm, host, items, index)?;
        vm.root_temp(value);
        let mapped = map_argument(vm, host, mapfn, this_arg, value, index)?;
        vm.root_temp(mapped);
        values.push(mapped);
    }
    make_array_owned(vm, values)
}

fn map_argument(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mapfn: Value,
    this_arg: Value,
    value: Value,
    index: u32,
) -> R<Value> {
    if mapfn.is_undefined() {
        return Ok(value);
    }
    let key = index_key(index);
    vm.call_value(mapfn, this_arg, &[value, key], host)
}

pub(super) fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0)
}

pub(super) fn is_array_object(vm: &Vm, value: Value) -> bool {
    value
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Array)
}

pub(super) fn require_callable(vm: &Vm, value: Value) -> R<()> {
    if is_callable(vm, value) {
        Ok(())
    } else {
        Err(err(ErrorKind::TypeError, CALLBACK_ERROR))
    }
}

pub(super) fn index_key(index: u32) -> Value {
    match i32::try_from(index) {
        Ok(int) => Value::from_i32(int),
        Err(_) => Value::from_number(f64::from(index)),
    }
}

pub(super) fn to_length(vm: &mut Vm, value: Value) -> R<u32> {
    if value.is_undefined() {
        return Ok(0);
    }
    if let Some(int) = value.as_i32() {
        return Ok(if int <= 0 { 0 } else { int as u32 });
    }
    let number = to_num(vm, value)?;
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() || number > f64::from(u32::MAX) {
        return Err(err(ErrorKind::RangeError, "invalid array length"));
    }
    Ok(number.floor() as u32)
}

pub(super) fn length_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<u32> {
    if target.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "cannot convert null or undefined to object",
        ));
    }
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
    {
        return Ok(array_len(vm, id));
    }
    if let Some(id) = target.as_string() {
        return Ok(vm.heap.strings.len(id));
    }
    let atom = vm.atoms.intern("length");
    let value = get_property(vm, host, target, atom)?;
    to_length(vm, value)
}

pub(super) fn write_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    length: u32,
) -> R<()> {
    let atom = vm.atoms.intern("length");
    let value = Value::from_number(f64::from(length));
    if set_property(vm, host, target, atom, value, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array length"))
}

pub(super) fn get_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u32,
) -> R<Value> {
    get_element(vm, host, target, index_key(index))
}

pub(super) fn has_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u32,
) -> R<bool> {
    if let Some(id) = target.as_object() {
        let header = vm.heap.header(id);
        if let Some(elements) = header.elements
            && let Some(value) = vm.heap.elements.get_elem(elements, index)
            && !value.is_empty()
        {
            return Ok(true);
        }
        if header.kind == ObjectKind::TypedArray {
            let atom = vm.atoms.intern("length");
            let length = get_property(vm, host, target, atom)?;
            return Ok(f64::from(index) < to_num(vm, length)?);
        }
    }
    if let Some(id) = target.as_string() {
        return Ok(index < vm.heap.strings.len(id));
    }
    if !target.is_object() {
        return Ok(false);
    }
    let atom = crate::vm::ops::value_to_atom(vm, index_key(index))?;
    has_property(vm, host, target, atom)
}

pub(super) fn put_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u32,
    value: Value,
) -> R<()> {
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
    {
        ensure_elements(vm, id);
        if let Some(elements) = vm.heap.elements_of(id)
            && vm.heap.elements.set_elem(elements, index, value)
        {
            return Ok(());
        }
    }
    if set_element(vm, host, target, index_key(index), value, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array element"))
}

pub(super) fn delete_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u32,
) -> R<()> {
    let Some(id) = target.as_object() else {
        return Ok(());
    };
    let header = vm.heap.header(id);
    if let Some(elements) = header.elements
        && let Some(kind) = vm.heap.elements.get_mut(elements)
    {
        set_hole(kind, index);
    }
    if matches!(
        header.kind,
        ObjectKind::Array | ObjectKind::TypedArray | ObjectKind::Host
    ) {
        return Ok(());
    }
    let atom = crate::vm::ops::value_to_atom(vm, index_key(index))?;
    let _ = delete_property(vm, host, target, atom)?;
    Ok(())
}

fn set_hole(kind: &mut ElementsKind, index: u32) {
    if matches!(
        kind,
        ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_)
    ) {
        let _ = kind.promote_to_values();
    }
    match kind {
        ElementsKind::PackedValues(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = Value::EMPTY;
            }
        }
        ElementsKind::Sparse(map) => {
            map.remove(&index);
        }
        _ => {}
    }
}

pub(super) fn relative_index(vm: &mut Vm, value: Value, len: u32) -> R<i64> {
    let number = if value.is_undefined() {
        0.0
    } else if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, value)?
    };
    if number.is_nan() {
        return Ok(0);
    }
    let truncated = if number.is_infinite() {
        if number > 0.0 { i64::MAX } else { i64::MIN / 2 }
    } else {
        number.trunc() as i64
    };
    if truncated < 0 {
        Ok(truncated.saturating_add(i64::from(len)))
    } else {
        Ok(truncated)
    }
}

pub(super) fn root_args(vm: &mut Vm, args: &[Value]) {
    for &value in args {
        vm.root_temp(value);
    }
}

pub(super) fn root_kind_values(vm: &mut Vm, kind: &ElementsKind) {
    match kind {
        ElementsKind::PackedValues(data) => {
            for &value in data {
                vm.root_temp(value);
            }
        }
        ElementsKind::Sparse(map) => {
            for &value in map.values() {
                vm.root_temp(value);
            }
        }
        _ => {}
    }
}

pub(super) fn array_from_kind(vm: &mut Vm, kind: ElementsKind) -> R<Value> {
    with_roots(vm, |vm| {
        root_kind_values(vm, &kind);
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        let elements = vm.heap.alloc_elements(kind);
        let mut header = vm.heap.header(id);
        header.elements = Some(elements);
        vm.heap.set_header(id, &header);
        Ok(value)
    })
}

pub(super) fn take_kind(vm: &mut Vm, id: ObjectId) -> Option<(ElementsId, ElementsKind)> {
    let elements = vm.heap.elements_of(id)?;
    let slot = vm.heap.elements.get_mut(elements)?;
    Some((elements, core::mem::replace(slot, ElementsKind::Empty)))
}

pub(super) fn restore_kind(vm: &mut Vm, elements: ElementsId, kind: ElementsKind) {
    if let Some(slot) = vm.heap.elements.get_mut(elements) {
        *slot = kind;
    }
}

fn array_push(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = ensure_elements(vm, id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && let Some(len) = array_ops::push_dense(kind, args)
        {
            return Ok(Value::from_number(f64::from(len)));
        }
        let len = length_of(vm, host, this)?;
        let count = u32::try_from(args.len())
            .map_err(|_| err(ErrorKind::RangeError, "invalid array length"))?;
        let new_len = len
            .checked_add(count)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid array length"))?;
        for (offset, &value) in args.iter().enumerate() {
            put_at(vm, host, this, len + offset as u32, value)?;
        }
        write_length(vm, host, this, new_len)?;
        Ok(Value::from_number(f64::from(new_len)))
    })
}

fn array_pop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && !matches!(kind, ElementsKind::Sparse(_))
        {
            return Ok(array_ops::pop_dense(kind).unwrap_or(Value::UNDEFINED));
        }
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::UNDEFINED);
        }
        let index = len - 1;
        let value = get_at(vm, host, this, index)?;
        vm.root_temp(value);
        delete_at(vm, host, this, index)?;
        write_length(vm, host, this, index)?;
        Ok(value)
    })
}

fn array_shift(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && !matches!(kind, ElementsKind::Sparse(_))
        {
            return Ok(array_ops::shift_dense(kind).unwrap_or(Value::UNDEFINED));
        }
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::UNDEFINED);
        }
        let first = get_at(vm, host, this, 0)?;
        vm.root_temp(first);
        shift_elements(vm, host, this, len)?;
        Ok(first)
    })
}

fn shift_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, len: u32) -> R<()> {
    for index in 1..len {
        if has_at(vm, host, target, index)? {
            let value = get_at(vm, host, target, index)?;
            put_at(vm, host, target, index - 1, value)?;
        } else {
            delete_at(vm, host, target, index - 1)?;
        }
    }
    delete_at(vm, host, target, len - 1)?;
    write_length(vm, host, target, len - 1)
}

fn array_unshift(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = ensure_elements(vm, id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && let Some(len) = array_ops::unshift_dense(kind, args)
        {
            return Ok(Value::from_number(f64::from(len)));
        }
        let len = length_of(vm, host, this)?;
        let count = u32::try_from(args.len())
            .map_err(|_| err(ErrorKind::RangeError, "invalid array length"))?;
        let new_len = len
            .checked_add(count)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid array length"))?;
        unshift_elements(vm, host, this, len, count)?;
        for (offset, &value) in args.iter().enumerate() {
            put_at(vm, host, this, offset as u32, value)?;
        }
        write_length(vm, host, this, new_len)?;
        Ok(Value::from_number(f64::from(new_len)))
    })
}

fn unshift_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u32,
    count: u32,
) -> R<()> {
    if count == 0 {
        return Ok(());
    }
    let mut cursor = len;
    while cursor > 0 {
        let from = cursor - 1;
        let to = from + count;
        if has_at(vm, host, target, from)? {
            let value = get_at(vm, host, target, from)?;
            put_at(vm, host, target, to, value)?;
        } else {
            delete_at(vm, host, target, to)?;
        }
        cursor -= 1;
    }
    Ok(())
}

pub(super) fn array_reverse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && array_ops::reverse_dense(kind)
        {
            return Ok(this);
        }
        let len = length_of(vm, host, this)?;
        let mut lower = 0u32;
        let middle = len / 2;
        while lower < middle {
            let upper = len - 1 - lower;
            let low_has = has_at(vm, host, this, lower)?;
            let high_has = has_at(vm, host, this, upper)?;
            swap_positions(vm, host, this, lower, low_has, upper, high_has)?;
            lower += 1;
        }
        Ok(this)
    })
}

fn swap_positions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    lower: u32,
    low_has: bool,
    upper: u32,
    high_has: bool,
) -> R<()> {
    match (low_has, high_has) {
        (true, true) => {
            let low = get_at(vm, host, target, lower)?;
            vm.root_temp(low);
            let high = get_at(vm, host, target, upper)?;
            vm.root_temp(high);
            put_at(vm, host, target, upper, low)?;
            put_at(vm, host, target, lower, high)?;
        }
        (true, false) => {
            let low = get_at(vm, host, target, lower)?;
            vm.root_temp(low);
            put_at(vm, host, target, upper, low)?;
            delete_at(vm, host, target, lower)?;
        }
        (false, true) => {
            let high = get_at(vm, host, target, upper)?;
            vm.root_temp(high);
            put_at(vm, host, target, lower, high)?;
            delete_at(vm, host, target, upper)?;
        }
        (false, false) => {}
    }
    Ok(())
}

fn array_fill(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let value = arg(args, 0);
        vm.root_temp(value);
        let len = length_of(vm, host, this)?;
        let start = normalize_index(vm, arg(args, 1), len, 0)?;
        let end = normalize_index(vm, arg(args, 2), len, len)?;
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && array_ops::fill_dense(kind, start, end, value)
        {
            return Ok(this);
        }
        for index in start..end {
            put_at(vm, host, this, index, value)?;
        }
        Ok(this)
    })
}

fn array_copy_within(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let target = normalize_index(vm, arg(args, 0), len, 0)?;
        let start = normalize_index(vm, arg(args, 1), len, 0)?;
        let end = normalize_index(vm, arg(args, 2), len, len)?;
        let count = end.saturating_sub(start).min(len.saturating_sub(target));
        if count == 0 {
            return Ok(this);
        }
        if let Some(id) = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array)
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && array_ops::copy_within_dense(kind, start, target, count)
        {
            return Ok(this);
        }
        copy_within_generic(vm, host, this, start, target, count)?;
        Ok(this)
    })
}

fn copy_within_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_value: Value,
    from: u32,
    to: u32,
    count: u32,
) -> R<()> {
    let backward = from < to && to < from + count;
    if backward {
        let mut cursor = count;
        while cursor > 0 {
            cursor -= 1;
            copy_position(vm, host, target_value, from + cursor, to + cursor)?;
        }
        return Ok(());
    }
    for offset in 0..count {
        copy_position(vm, host, target_value, from + offset, to + offset)?;
    }
    Ok(())
}

pub(super) fn copy_position(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_value: Value,
    from: u32,
    to: u32,
) -> R<()> {
    if has_at(vm, host, target_value, from)? {
        let value = get_at(vm, host, target_value, from)?;
        put_at(vm, host, target_value, to, value)?;
    } else {
        delete_at(vm, host, target_value, to)?;
    }
    Ok(())
}
