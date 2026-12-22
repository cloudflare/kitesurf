// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 `Array` constructor and `Array.prototype` builtins.

mod extra;
mod format;
mod from;
mod from_async;
mod generic;
mod iter_slots;
mod join;
mod ops;
mod sort_host;
#[cfg(test)]
mod extra_tests;
#[cfg(test)]
mod ops_tests;

use super::array_ops;
use super::{
    FALSE, Host, MAX_ARRAY_MATERIALIZE_LEN, MAX_DENSE_ARRAY_LEN, R, TRUE, alloc_proto, arg,
    array_len, array_with_len, ctor, ensure_elements, err, fresh_object, make_array,
    make_array_owned, method, to_bool, to_num, with_roots,
};
use crate::atom::Atom;
use crate::builtins::symbol::{
    SYMBOL_IS_CONCAT_SPREADABLE, SYMBOL_ITERATOR as WELL_KNOWN_ITERATOR, SYMBOL_SPECIES,
    SYMBOL_UNSCOPABLES,
};
use crate::error::ErrorKind;
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind, SlabClass, SparseElements};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{ELEMENT_ACCESS_WORK, Vm, get_element, get_property, set_property};
use from::{array_from, array_of};
use generic::{
    array_length_writable, charged_dense, coerce_callback_this, construct_species,
    create_data_property_or_throw, define_values, delete_at, dense_mutable, elements_have_holes,
    has_at, index_atom, is_callable, is_constructor, proto_range_clear, put_at, species_info,
    to_object,
};

const SYMBOL_CONCAT_SPREADABLE: SymbolId = SYMBOL_IS_CONCAT_SPREADABLE;
const SYMBOL_ITERATOR: SymbolId = WELL_KNOWN_ITERATOR;
pub(super) const ITER_PROTO_SLOT: &str = "\0ksArrayIterProto";
pub(super) const ITER_TARGET_SLOT: &str = "\0ksArrayIterTarget";
pub(super) const ITER_INDEX_SLOT: &str = "\0ksArrayIterIndex";
pub(super) const ITER_KIND_SLOT: &str = "\0ksArrayIterKind";

const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

#[rustfmt::skip] pub(crate) fn create_array_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, kind: i32) -> R<Value> { ops::make_array_iterator(vm, host, this, kind) }
pub(super) fn hidden_iter_atom(vm: &mut Vm, name: &str) -> Atom {
    let raw = vm.atoms.intern(name);
    Atom::from_symbol(SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}
const CALLBACK_ERROR: &str = "callback is not a function";
pub(super) const MAX_SAFE_LENGTH_U64: u64 = 9_007_199_254_740_991;
const MAX_SAFE_LENGTH: u64 = MAX_SAFE_LENGTH_U64;
const MAX_ARRAY_LENGTH: u64 = u32::MAX as u64;

struct InstallHost;

impl HostHooks<Vm> for InstallHost {}

/// Installs all `Array` and `Array.prototype` builtins into the realm.
pub fn install_array_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let mut host = InstallHost;
    let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let array_proto = match intrinsics.array_proto.or(vm.intrinsics.array_proto) {
        Some(proto) => proto,
        None => {
            let proto = alloc_proto(vm, object_proto);
            intrinsics.array_proto = Some(proto);
            vm.intrinsics.array_proto = Some(proto);
            proto
        }
    };
    vm.intrinsics.array_proto = Some(array_proto);
    let base = vm.enter_roots();
    reset_array_proto(vm, array_proto);
    install_array(vm, &mut host, array_proto, object_proto);
    let values = Atom::from_symbol(SYMBOL_ITERATOR);
    intrinsics.array_values = crate::builtins::object::own_entry(vm, array_proto, values)
        .and_then(|entry| entry.value.as_object());
    vm.intrinsics.array_values = intrinsics.array_values;
    vm.exit_roots(base);
}

/// Turns `%Array.prototype%` into a fresh Array exotic object before methods
/// are installed, discarding the minimal stub previously installed on it.
fn reset_array_proto(vm: &mut Vm, array_proto: ObjectId) {
    let mut header = vm.heap.header(array_proto);
    header.kind = ObjectKind::Array;
    header.shape = ShapeId::EMPTY;
    header.aux = 0;
    header.elements = None;
    header.flags |= FLAG_EXTENSIBLE | FLAG_IS_PROTO;
    vm.heap.set_header(array_proto, &header);
    let elements = vm.heap.alloc_elements(ElementsKind::Empty);
    let mut header = vm.heap.header(array_proto);
    header.elements = Some(elements);
    vm.heap.set_header(array_proto, &header);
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
    if let Some(ctor_id) = ctor_value.as_object() {
        let prototype_atom = vm.atoms.intern("prototype");
        let _ = crate::builtins::object::define_data(
            vm,
            ctor_id,
            prototype_atom,
            Value::from_object(array_proto),
            PropertyFlags::NONE,
        );
    }
    install_array_species(vm, host, ctor_value);
    method(vm, host, ctor_value, "isArray", array_is_array);
    method(vm, host, ctor_value, "from", array_from);
    method(vm, host, ctor_value, "of", array_of);
    from_async::install(vm, host, ctor_value);

    let proto_value = Value::from_object(array_proto);
    let constructor_atom = vm.atoms.intern("constructor");
    let _ = crate::builtins::object::define_data(
        vm,
        array_proto,
        constructor_atom,
        ctor_value,
        PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE,
    );
    install_unscopables(vm, host, array_proto);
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

fn array_species_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(this)
}

fn install_array_species(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor_value: Value) {
    let Some(_ctor_id) = ctor_value.as_object() else {
        return;
    };
    let species_name = vm.atoms.intern("species");
    let getter = vm.register_native(species_name, array_species_getter);
    crate::builtins::object::set_function_meta(vm, getter, "get [Symbol.species]", 0);
    let desc_id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class0,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let desc = Value::from_object(desc_id);
    vm.root_temp(desc);
    let get_atom = vm.atoms.intern("get");
    let _ =
        crate::builtins::object::define_data(vm, desc_id, get_atom, getter, PropertyFlags::DEFAULT);
    let configurable_atom = vm.atoms.intern("configurable");
    let _ = crate::builtins::object::define_data(
        vm,
        desc_id,
        configurable_atom,
        TRUE,
        PropertyFlags::DEFAULT,
    );
    let Some(object_value) = crate::builtins::object::get_global(vm, "Object") else {
        return;
    };
    let define_property_atom = vm.atoms.intern("defineProperty");
    let Ok(define_property) = get_property(vm, host, object_value, define_property_atom) else {
        return;
    };
    let species_value = Value::from_symbol(SYMBOL_SPECIES);
    let _ = vm.call_value(
        define_property,
        object_value,
        &[ctor_value, species_value, desc],
        host,
    );
}

fn install_unscopables(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, array_proto: ObjectId) {
    let unscopables = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class0,
        ShapeId::EMPTY,
        None,
    );
    for name in [
        "at",
        "copyWithin",
        "entries",
        "fill",
        "find",
        "findIndex",
        "findLast",
        "findLastIndex",
        "flat",
        "flatMap",
        "includes",
        "keys",
        "toReversed",
        "toSorted",
        "toSpliced",
        "values",
    ] {
        let atom = vm.atoms.intern(name);
        let _ = crate::builtins::object::define_data(
            vm,
            unscopables,
            atom,
            TRUE,
            PropertyFlags::DEFAULT,
        );
    }
    let _ = crate::builtins::object::define_data(
        vm,
        array_proto,
        Atom::from_symbol(SYMBOL_UNSCOPABLES),
        Value::from_object(unscopables),
        PropertyFlags::CONFIGURABLE,
    );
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

pub(crate) fn array_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let proto = if crate::builtins::number::is_construct_call(vm, this, array_ctor) {
        let atom = vm.atoms.intern("prototype");
        get_property(vm, host, this, atom)?
            .as_object()
            .or(vm.intrinsics.array_proto)
    } else {
        vm.intrinsics.array_proto
    };
    let value = if args.len() == 1
        && let Some(number) = args[0].as_f64()
    {
        if !number.is_finite()
            || number < 0.0
            || number.fract() != 0.0
            || number > f64::from(u32::MAX)
        {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        array_with_len(vm, number as u32)?
    } else {
        make_array(vm, args)?
    };
    if let (Some(id), Some(proto)) = (value.as_object(), proto) {
        let mut header = vm.heap.header(id);
        header.proto = Some(proto);
        vm.heap.set_header(id, &header);
    }
    Ok(value)
}

fn array_is_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let is_array = is_array_value(vm, host, arg(args, 0))?;
    Ok(if is_array { TRUE } else { FALSE })
}

/// ECMA-262 7.2.2 `IsArray`, unwrapping live proxy targets and rejecting revoked proxies.
fn is_array_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<bool> {
    let Some(id) = proxy_target(vm, value)? else {
        return Ok(false);
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Host {
        return Ok(header.kind == ObjectKind::Array);
    }
    host.host_is_array(vm, header.host_handle())
}

fn proxy_target(vm: &Vm, value: Value) -> R<Option<ObjectId>> {
    let Some(mut id) = value.as_object() else {
        return Ok(None);
    };
    loop {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Proxy && header.shape != ShapeId::PROXY {
            return Ok(Some(id));
        }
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
    }
}

pub(super) fn require_callable(vm: &Vm, value: Value) -> R<()> {
    if is_callable(vm, value) {
        Ok(())
    } else {
        Err(err(ErrorKind::TypeError, CALLBACK_ERROR))
    }
}

pub(super) fn index_key<T: Into<u64>>(index: T) -> Value {
    let index = index.into();
    match i32::try_from(index) {
        Ok(int) => Value::from_i32(int),
        Err(_) => Value::from_number(index as f64),
    }
}

pub(super) fn to_length(vm: &mut Vm, host: Host<'_>, value: Value) -> R<u64> {
    if value.is_undefined() {
        return Ok(0);
    }
    if let Some(int) = value.as_i32() {
        return Ok(if int <= 0 { 0 } else { int as u64 });
    }
    let number = to_num(vm, host, value)?;
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() || number >= MAX_SAFE_LENGTH as f64 {
        return Ok(MAX_SAFE_LENGTH);
    }
    Ok(number.floor() as u64)
}
pub(super) fn length_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<u64> {
    let value = length_value(vm, host, target)?;
    to_length(vm, host, value)
}

fn length_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<Value> {
    if target.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "cannot convert null or undefined to object",
        ));
    }
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
    {
        let header = vm.heap.header(id);
        if header.shape == ShapeId::DICT {
            let length_atom = vm.atoms.intern("length");
            if crate::builtins::object::own_entry(vm, id, length_atom).is_some() {
                return get_property(vm, host, target, length_atom);
            }
            let length = dict_array_length(vm, id);
            return Ok(Value::from_number(length as f64));
        }
        return Ok(Value::from_number(f64::from(array_len(vm, id))));
    }
    if let Some(id) = target.as_string() {
        return Ok(Value::from_number(f64::from(vm.heap.strings.len(id))));
    }
    let atom = vm.atoms.intern("length");
    get_property(vm, host, target, atom)
}

fn dict_array_length(vm: &Vm, id: ObjectId) -> u64 {
    let header = vm.heap.header(id);
    let mut length = u64::from(array_len(vm, id));
    let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
        return length;
    };
    for entry in dict.iter() {
        if let Some(text) = vm.atoms.resolve(entry.atom)
            && let Ok(index) = text.parse::<u32>()
            && index != u32::MAX
        {
            length = length.max(u64::from(index.saturating_add(1)));
        }
    }
    length
}

pub(super) fn write_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    length: u64,
) -> R<()> {
    let atom = vm.atoms.intern("length");
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
    {
        if !array_length_writable(vm, id) {
            let _ = length_of(vm, host, target)?;
            return Err(err(ErrorKind::TypeError, "cannot set array length"));
        }
        if length > MAX_ARRAY_LENGTH {
            return Err(err(ErrorKind::RangeError, "invalid array length"));
        }
        let length = length as u32;
        let header = vm.heap.header(id);
        let needs_elements = match header.elements {
            Some(elements) => match vm.heap.elements.get_mut(elements) {
                Some(kind) => resize_array_kind(kind, length),
                None => length > 0,
            },
            None => length > 0,
        };
        if needs_elements {
            let kind = if length > MAX_DENSE_ARRAY_LEN {
                ElementsKind::Sparse(SparseElements::with_len(length))
            } else {
                ElementsKind::PackedValues(vec![Value::EMPTY; length as usize])
            };
            let holes = vm.heap.alloc_elements(kind);
            let mut header = vm.heap.header(id);
            header.elements = Some(holes);
            vm.heap.set_header(id, &header);
        }
        let header = vm.heap.header(id);
        if header.shape == ShapeId::DICT
            && let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux)
            && let Some(entry) = dict.get_mut(atom)
        {
            entry.value = Value::from_number(f64::from(length));
        }
        return Ok(());
    }
    let value = Value::from_number(length as f64);
    if set_property(vm, host, target, atom, value, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array length"))
}

fn resize_array_kind(kind: &mut ElementsKind, length: u32) -> bool {
    if length > MAX_DENSE_ARRAY_LEN {
        kind.make_sparse(length);
        return false;
    }
    match kind {
        ElementsKind::PackedI32(data) => {
            if length as usize <= data.len() {
                data.truncate(length as usize);
            } else {
                kind.promote_to_values();
                if let ElementsKind::PackedValues(values) = kind {
                    values.resize(length as usize, Value::EMPTY);
                }
            }
            false
        }
        ElementsKind::PackedF64(data) => {
            if length as usize <= data.len() {
                data.truncate(length as usize);
            } else {
                kind.promote_to_values();
                if let ElementsKind::PackedValues(values) = kind {
                    values.resize(length as usize, Value::EMPTY);
                }
            }
            false
        }
        ElementsKind::PackedValues(data) => {
            data.resize(length as usize, Value::EMPTY);
            false
        }
        ElementsKind::Sparse(map) => {
            map.retain(|key, _| *key < length);
            map.set_length(length);
            false
        }
        ElementsKind::Empty => length > 0,
    }
}

pub(super) fn get_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
) -> R<Value> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    if index <= i32::MAX as u64 {
        return get_element(vm, host, target, index_key(index));
    }
    let atom = index_atom(vm, index);
    get_property(vm, host, target, atom)
}

pub(super) fn relative_index(vm: &mut Vm, host: Host<'_>, value: Value, len: u64) -> R<i64> {
    let number = if value.is_undefined() {
        0.0
    } else if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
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
        Ok(truncated.saturating_add(len as i64))
    } else {
        Ok(truncated)
    }
}

/// ECMA-262 index normalization clamped to `[0, len]`.
pub(super) fn normalize_index_u64(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    len: u64,
    default: u64,
) -> R<u64> {
    if value.is_undefined() {
        return Ok(default);
    }
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
    };
    if number.is_nan() {
        return Ok(0);
    }
    if number == f64::INFINITY {
        return Ok(len);
    }
    if number == f64::NEG_INFINITY {
        return Ok(0);
    }
    let truncated = number.trunc();
    let index = if truncated < 0.0 {
        (len as f64 + truncated).max(0.0) as u64
    } else {
        truncated.min(len as f64) as u64
    };
    Ok(index.min(len))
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
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let count = args.len() as u64;
        if let Ok(count32) = u32::try_from(args.len())
            && let Some(id) = this.as_object().filter(|&id| dense_mutable(vm, id))
        {
            let len = array_len(vm, id);
            if len
                .checked_add(count32)
                .is_some_and(|total| total <= MAX_DENSE_ARRAY_LEN)
                && proto_range_clear(vm, id, len, count32)
                && let Some(elements) = ensure_elements(vm, id)
                && let Some(kind) = vm.heap.elements.get_mut(elements)
                && let Some(len) = array_ops::push_dense(kind, args)
            {
                return Ok(Value::from_number(f64::from(len)));
            }
        }
        let len = length_of(vm, host, this)?;
        let new_len = len
            .checked_add(count)
            .filter(|&value| value <= MAX_SAFE_LENGTH)
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid array length"))?;
        for (offset, &value) in args.iter().enumerate() {
            put_at(vm, host, this, len + offset as u64, value)?;
        }
        write_length(vm, host, this, new_len)?;
        Ok(Value::from_number(new_len as f64))
    })
}

fn array_pop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if let Some(id) = this
            .as_object()
            .filter(|&id| dense_mutable(vm, id) && !elements_have_holes(vm, id))
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
        {
            return Ok(array_ops::pop_dense(kind).unwrap_or(Value::UNDEFINED));
        }
        let len = length_of(vm, host, this)?;
        if len == 0 {
            write_length(vm, host, this, 0)?;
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
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if let Some(id) = charged_dense(vm, this, len)?
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
        {
            return Ok(array_ops::shift_dense(kind).unwrap_or(Value::UNDEFINED));
        }
        if len == 0 {
            write_length(vm, host, this, 0)?;
            return Ok(Value::UNDEFINED);
        }
        let first = get_at(vm, host, this, 0)?;
        vm.root_temp(first);
        shift_elements(vm, host, this, len)?;
        Ok(first)
    })
}

fn shift_elements(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, len: u64) -> R<()> {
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
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let count = args.len() as u64;
        if let Ok(count32) = u32::try_from(args.len())
            && let Some(id) = this.as_object().filter(|&id| dense_mutable(vm, id))
        {
            let len = array_len(vm, id);
            vm.charge_work(u64::from(len) + count)?;
            if let Some(total) = len.checked_add(count32)
                && total <= MAX_DENSE_ARRAY_LEN
                && proto_range_clear(vm, id, 0, total)
                && let Some(elements) = ensure_elements(vm, id)
                && let Some(kind) = vm.heap.elements.get_mut(elements)
                && let Some(len) = array_ops::unshift_dense(kind, args)
            {
                return Ok(Value::from_number(f64::from(len)));
            }
        }
        let len = length_of(vm, host, this)?;
        let new_len = len
            .checked_add(count)
            .filter(|&value| value <= MAX_SAFE_LENGTH)
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid array length"))?;
        unshift_elements(vm, host, this, len, count)?;
        for (offset, &value) in args.iter().enumerate() {
            put_at(vm, host, this, offset as u64, value)?;
        }
        write_length(vm, host, this, new_len)?;
        Ok(Value::from_number(new_len as f64))
    })
}

fn unshift_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
    count: u64,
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
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if let Some(id) = charged_dense(vm, this, len)?
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && array_ops::reverse_dense(kind)
        {
            return Ok(this);
        }
        let mut lower = 0u64;
        let middle = len / 2;
        while lower < middle {
            let upper = len - 1 - lower;
            let low = if has_at(vm, host, this, lower)? {
                let value = get_at(vm, host, this, lower)?;
                vm.root_temp(value);
                Some(value)
            } else {
                None
            };
            let high = if has_at(vm, host, this, upper)? {
                let value = get_at(vm, host, this, upper)?;
                vm.root_temp(value);
                Some(value)
            } else {
                None
            };
            match (low, high) {
                (Some(low), Some(high)) => {
                    put_at(vm, host, this, lower, high)?;
                    put_at(vm, host, this, upper, low)?;
                }
                (Some(low), None) => {
                    delete_at(vm, host, this, lower)?;
                    put_at(vm, host, this, upper, low)?;
                }
                (None, Some(high)) => {
                    put_at(vm, host, this, lower, high)?;
                    delete_at(vm, host, this, upper)?;
                }
                (None, None) => {}
            }
            lower += 1;
        }
        Ok(this)
    })
}

fn array_fill(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let value = arg(args, 0);
        vm.root_temp(value);
        let len = length_of(vm, host, this)?;
        let start = normalize_index_u64(vm, host, arg(args, 1), len, 0)?;
        let end = normalize_index_u64(vm, host, arg(args, 2), len, len)?;
        if start < end
            && let (Ok(start32), Ok(end32)) = (u32::try_from(start), u32::try_from(end))
            && let Some(id) = charged_dense(vm, this, end - start)?
            && proto_range_clear(vm, id, start32, end32 - start32)
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && array_ops::fill_dense(kind, start32, end32, value)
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
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let target = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
        let start = normalize_index_u64(vm, host, arg(args, 1), len, 0)?;
        let end = normalize_index_u64(vm, host, arg(args, 2), len, len)?;
        let count = end.saturating_sub(start).min(len.saturating_sub(target));
        if count == 0 {
            return Ok(this);
        }
        if let (Ok(start32), Ok(target32), Ok(count32)) = (
            u32::try_from(start),
            u32::try_from(target),
            u32::try_from(count),
        ) && let Some(id) = charged_dense(vm, this, count)?
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(kind) = vm.heap.elements.get_mut(elements)
            && array_ops::copy_within_dense(kind, start32, target32, count32)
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
    from: u64,
    to: u64,
    count: u64,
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
    from: u64,
    to: u64,
) -> R<()> {
    if has_at(vm, host, target_value, from)? {
        let value = get_at(vm, host, target_value, from)?;
        put_at(vm, host, target_value, to, value)?;
    } else {
        delete_at(vm, host, target_value, to)?;
    }
    Ok(())
}

#[cfg(test)]
#[rustfmt::skip]
mod host_array_tests {
    use super::*;
    use crate::error::JsError;
    use crate::host::HostHandle;
    use crate::realm::Realm;
    struct ArrayHost;
    impl HostHooks<Vm> for ArrayHost {
        fn host_is_array(&mut self, _vm: &mut Vm, h: HostHandle) -> Result<bool, JsError> { Ok(h == HostHandle::new(7)) }
        fn host_get_prop(&mut self, vm: &mut Vm, h: HostHandle, _recv: Value, key: Atom) -> Result<Value, JsError> { Ok(if h == HostHandle::new(7) && vm.atoms.resolve(key) == Some("length") { Value::from_i32(2) } else { Value::UNDEFINED }) }
        fn host_get_elem(&mut self, _vm: &mut Vm, _h: HostHandle, idx: u32) -> Result<Value, JsError> { Ok(Value::from_i32(idx as i32 + 1)) }
        fn host_has_prop(&mut self, _vm: &mut Vm, h: HostHandle, _key: Value) -> Result<bool, JsError> { Ok(h == HostHandle::new(7)) }
        fn host_own_keys(&mut self, _vm: &mut Vm, _h: HostHandle) -> Result<Vec<Value>, JsError> { Ok(Vec::new()) }
    }
    #[test]
    fn host_arrays_are_treated_as_arrays() {
        let mut realm = Realm::new().expect("realm"); let mut host = ArrayHost;
        for (handle, name) in [(7, "hostArr"), (8, "hostObj")] { let value = realm.vm.alloc_host_object(HostHandle::new(handle), false); let atom = realm.vm.intern(name); realm.vm.declare_global(atom, value, true); }
        let source = r#"Array.isArray(hostArr) + "|" + Array.isArray(hostObj) + "|" + Array.isArray(new Proxy(hostArr, {})) + "|" + JSON.stringify(hostArr) + "|" + JSON.stringify(hostObj) + "|" + [0].concat(hostArr, hostObj).length + "|" + [[hostArr], hostObj].flat(2).length + "|" + [0].flatMap(() => hostArr)"#;
        let value = realm.vm.eval_source(source, &mut host).expect("eval host array");
        let text = crate::builtins::to_text(&mut realm.vm, &mut host, value).expect("text");
        assert_eq!(text, "true|false|true|[1,2]|{}|4|3|1,2");
    }
}
