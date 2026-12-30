// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 `Array` constructor and `Array.prototype` builtins.

pub(crate) mod concat;
mod extra;
mod format;
pub(crate) mod from;
mod cold_prelude;
mod generic;
mod iter_slots;
pub(crate) mod join;
mod ops;
use alloc::format;
use alloc::boxed::Box;

pub(crate) use ops::{entries, iterator_at, iterator_at_kind, iterator_step, keys};
mod sort_host;
#[cfg(test)]
mod callback_tests;
#[cfg(test)]
mod concat_tests;
#[cfg(test)]
mod extra_tests;
#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod ops_tests;
#[cfg(test)]
mod sort_tests;

use super::array_ops;
use super::meta::{MethodImpl, MethodSpec, define_method_native, install_methods};
use super::object::{define_accessor, define_data};
use super::{
    FALSE, Host, MAX_DENSE_ARRAY_LEN, R, TRUE, alloc_dense_values, alloc_proto, arg, array_len,
    charge_dense_growth, ctor, ensure_elements, err, fresh_object, grow_dense_values,
    make_array_owned, to_bool, to_num, with_roots,
};
use crate::atom::Atom;
use crate::platform::math;
use crate::builtins::symbol::{
    SYMBOL_IS_CONCAT_SPREADABLE, SYMBOL_ITERATOR as WELL_KNOWN_ITERATOR, SYMBOL_SPECIES,
    SYMBOL_UNSCOPABLES,
};
use crate::error::ErrorKind;
use crate::heap::{
    ElementsKind, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, FLAG_SHARED_ELEMENTS,
    ObjectKind, SlabClass, SparseElements,
};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{
    Callback, ELEMENT_ACCESS_WORK, Vm, get_element, get_property, set_property, with_callback_dyn,
};
use from::array_from;
pub(crate) use generic::{
    array_species_is_default, check_array_protocol_flags, makes_plain_arrays, present_at, value_at,
};
use generic::{
    array_length_writable, charged_dense, charged_dense_range, create_data_property_or_throw,
    delete_at, dense_mutable, index_atom, is_callable, proto_range_clear, put_at, shiftable,
    species_create, to_object,
};

const SYMBOL_CONCAT_SPREADABLE: SymbolId = SYMBOL_IS_CONCAT_SPREADABLE;
const SYMBOL_ITERATOR: SymbolId = WELL_KNOWN_ITERATOR;
#[rustfmt::skip] pub(crate) fn create_array_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, kind: i32) -> R<Value> { ops::make_array_iterator(vm, host, this, kind) }
pub(super) const MAX_SAFE_LENGTH_U64: u64 = 9_007_199_254_740_991;
const MAX_SAFE_LENGTH: u64 = MAX_SAFE_LENGTH_U64;
const MAX_ARRAY_LENGTH: u64 = u32::MAX as u64;

const ARRAY_CTOR_METHODS: &[MethodSpec] = &[
    MethodSpec::direct("isArray", array_is_array),
    MethodSpec::direct("from", array_from),
];

const ARRAY_PROTO_METHODS: &[MethodSpec] = &[
    MethodSpec::direct("push", array_push),
    MethodSpec::direct("pop", array_pop),
    MethodSpec::direct("shift", array_shift),
    MethodSpec::direct("unshift", array_unshift),
    MethodSpec::direct("reverse", array_reverse),
    MethodSpec::direct("sort", ops::sort),
    MethodSpec::direct("splice", ops::splice),
    MethodSpec::direct("fill", array_fill),
    MethodSpec::direct("copyWithin", array_copy_within),
];

struct InstallHost;

impl HostHooks<Vm> for InstallHost {}

/// Installs all `Array` and `Array.prototype` builtins into the realm.
#[optimize(size)]
#[inline(never)]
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
    let ctor_id = install_array(vm, &mut host, array_proto, object_proto);
    intrinsics.array_ctor = ctor_id;
    vm.intrinsics.array_ctor = ctor_id;
    let values = Atom::from_symbol(SYMBOL_ITERATOR);
    intrinsics.array_values = crate::builtins::object::own_entry(vm, array_proto, values)
        .and_then(|entry| entry.value.as_object());
    vm.intrinsics.array_values = intrinsics.array_values;
    let slot = Atom::ARRAY_ITER_PROTO;
    if let Some(entry) = crate::builtins::object::own_entry(vm, array_proto, slot)
        && let Some(proto) = entry.value.as_object()
    {
        intrinsics.array_iterator = crate::vm::iterator_ids(vm, proto);
        vm.intrinsics.array_iterator = intrinsics.array_iterator;
    }
    vm.exit_roots(base);
}

/// Turns `%Array.prototype%` into a fresh Array exotic object before methods
/// are installed, discarding the minimal stub previously installed on it.
#[optimize(size)]
fn reset_array_proto(vm: &mut Vm, array_proto: ObjectId) {
    let mut header = vm.heap.header(array_proto);
    header.kind = ObjectKind::Array;
    header.shape = ShapeId::EMPTY;
    header.aux = 0;
    header.flags |= FLAG_EXTENSIBLE | FLAG_IS_PROTO;
    header.elements = None;
    vm.heap.set_header(array_proto, &header);
}

#[optimize(size)]
#[inline(never)]
fn install_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array_proto: ObjectId,
    object_proto: Option<ObjectId>,
) -> Option<ObjectId> {
    let array_atom = vm.atoms.intern("Array");
    let ctor_value = match vm.global_binding(array_atom) {
        Some(binding) if binding.defined && binding.value.is_object() => binding.value,
        _ => ctor(vm, host, "Array", array_ctor, Some(array_proto)),
    };
    if let Some(ctor_id) = ctor_value.as_object() {
        let prototype_atom = crate::atom::Atom::PROTOTYPE;
        let _ = define_data(
            vm,
            ctor_id,
            prototype_atom,
            Value::from_object(array_proto),
            PropertyFlags::NONE,
        );
    }
    install_species_getter(vm, host, ctor_value);
    install_methods(vm, host, ctor_value, ARRAY_CTOR_METHODS);

    let proto_value = Value::from_object(array_proto);
    let constructor_atom = crate::atom::Atom::CONSTRUCTOR;
    let _ = define_data(
        vm,
        array_proto,
        constructor_atom,
        ctor_value,
        PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE,
    );
    install_unscopables(vm, host, array_proto);
    install_methods(vm, host, proto_value, ARRAY_PROTO_METHODS);
    cold_prelude::install(vm, host, ctor_value, proto_value);

    let iterator_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    extra::install_extra(vm, host, array_proto, object_proto, iterator_atom);
    ctor_value.as_object()
}

fn array_species_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(this)
}

/// Reports whether `value` is the intrinsic `get [Symbol.species]` getter.
/// Shared by `Array` and `%TypedArray%` epoch-cached species intactness checks.
pub(crate) fn is_default_species_getter(vm: &Vm, value: Value) -> bool {
    super::number::is_construct_call(vm, value, array_species_getter)
}

/// Installs the built-in `[Symbol.species]` getter on a constructor.
#[optimize(size)]
#[inline(never)]
pub(super) fn install_species_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    ctor_value: Value,
) {
    let Some(id) = ctor_value.as_object() else {
        return;
    };
    let name = "get [Symbol.species]";
    let atom = vm.atoms.intern(name);
    let imp = MethodImpl::Direct(array_species_getter);
    let Some(getter) = define_method_native(vm, atom, name, imp, 0) else {
        return;
    };
    let species = Atom::from_symbol(SYMBOL_SPECIES);
    let getter = Value::from_object(getter);
    let _ = define_accessor(vm, id, species, getter, Value::UNDEFINED, false, true);
}

#[optimize(size)]
#[inline(never)]
fn install_unscopables(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, array_proto: ObjectId) {
    let unscopables = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class0,
        ShapeId::EMPTY,
        None,
    );
    let names = "at copyWithin entries fill find findIndex findLast findLastIndex \
                 flat flatMap includes keys toReversed toSorted toSpliced values";
    for name in names.split_ascii_whitespace() {
        let atom = vm.atoms.intern(name);
        let _ = define_data(vm, unscopables, atom, TRUE, PropertyFlags::DEFAULT);
    }
    let _ = define_data(
        vm,
        array_proto,
        Atom::from_symbol(SYMBOL_UNSCOPABLES),
        Value::from_object(unscopables),
        PropertyFlags::CONFIGURABLE,
    );
}

pub(crate) fn array_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    // Intrinsic Array.prototype is non-writable and non-configurable, so plain calls skip
    // the lookup while subclasses and Reflect.construct contexts still read newTarget.
    if this.as_object() != vm.intrinsics.array_ctor
        && crate::builtins::number::is_construct_call(vm, this, array_ctor)
    {
        return with_roots(vm, |vm| {
            let proto = crate::builtins::number::new_target_prototype(
                vm,
                host,
                this,
                vm.intrinsics.array_proto,
            )?;
            if let Some(id) = proto {
                vm.root_temp(Value::from_object(id));
            }
            generic::array_from_args(vm, args, proto)
        });
    }
    generic::array_from_args(vm, args, vm.intrinsics.array_proto)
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
pub(crate) fn is_array_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<bool> {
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
        Err(err(
            ErrorKind::TypeError,
            &format!(
                "{} is not a function",
                crate::builtins::describe::call_site_text(vm, value)
            ),
        ))
    }
}

pub(super) fn index_key(index: u64) -> Value {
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
    Ok(math::floor(number) as u64)
}
pub(super) fn length_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<u64> {
    // A dense array's length is its element count, which needs no conversion step.
    if let Some(id) = target.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Array && header.shape != ShapeId::DICT {
            return Ok(u64::from(array_len(vm, id)));
        }
    }
    let value = length_value(vm, host, target)?;
    to_length(vm, host, value)
}

fn length_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<Value> {
    if target.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert undefined or null to object",
        ));
    }
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Proxy
    {
        return crate::builtins::proxy::proxy_get(vm, host, id, Atom::LENGTH, target);
    }
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
    {
        let header = vm.heap.header(id);
        if header.shape == ShapeId::DICT {
            if crate::builtins::object::own_entry(vm, id, Atom::LENGTH).is_some() {
                return get_property(vm, host, target, Atom::LENGTH);
            }
            let length = dict_array_length(vm, id);
            return Ok(Value::from_number(length as f64));
        }
        return Ok(Value::from_number(f64::from(array_len(vm, id))));
    }
    if let Some(id) = target.as_string() {
        return Ok(Value::from_number(f64::from(vm.heap.strings.len(id))));
    }
    get_property(vm, host, target, Atom::LENGTH)
}

fn dict_array_length(vm: &Vm, id: ObjectId) -> u64 {
    let header = vm.heap.header(id);
    let mut length = u64::from(array_len(vm, id));
    let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
        return length;
    };
    for entry in dict.iter() {
        if let Some(index) = vm
            .atoms
            .resolve(entry.atom)
            .and_then(crate::builtins::object::parse_index_string)
        {
            length = length.max(u64::from(index) + 1);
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
    let atom = Atom::LENGTH;
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Proxy
    {
        let value = Value::from_number(length as f64);
        if crate::builtins::proxy::proxy_set(vm, host, id, atom, value, target)? {
            return Ok(());
        }
        return Err(crate::vm::property_errors::refused_by_proxy(
            vm, "set", atom,
        ));
    }
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Array
    {
        if !array_length_writable(vm, id) {
            let _ = length_of(vm, host, target)?;
            return Err(err(ErrorKind::TypeError, "cannot set array length"));
        }
        if length > MAX_ARRAY_LENGTH {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let length = length as u32;
        let existing = vm
            .heap
            .own_elements(id)
            .map_or(0, |e| vm.heap.elements.len(e));
        if length <= MAX_DENSE_ARRAY_LEN && length > existing {
            charge_dense_growth(vm, u64::from(length - existing))?;
        }
        let needs_elements = match vm
            .heap
            .own_elements(id)
            .and_then(|elements| vm.heap.elements.get_mut(elements))
        {
            Some(mut kind) => resize_array_kind(&mut kind, length)?,
            None => length > 0,
        };
        if needs_elements {
            let kind = if length > MAX_DENSE_ARRAY_LEN {
                ElementsKind::Sparse(Box::new(SparseElements::with_len(length)))
            } else {
                ElementsKind::PackedValues(alloc_dense_values(length as usize)?)
            };
            let holes = vm.heap.alloc_elements(kind);
            let mut header = vm.heap.header(id);
            header.elements = Some(holes);
            vm.heap.set_header(id, &header);
            vm.heap.elements.bump_detach_epoch();
        }
        let header = vm.heap.header(id);
        if header.shape == ShapeId::DICT
            && let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux)
            && let Some(entry) = dict.get_mut(atom)
        {
            entry.value = Value::from_number(f64::from(length));
        }
        crate::vm::property::bump_proto_if_needed(vm, id);
        return Ok(());
    }
    let value = Value::from_number(length as f64);
    if set_property(vm, host, target, atom, value, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array length"))
}

fn resize_array_kind(kind: &mut ElementsKind, length: u32) -> R<bool> {
    if length > MAX_DENSE_ARRAY_LEN {
        kind.make_sparse(length);
        return Ok(false);
    }
    let len = length as usize;
    if matches!(
        kind,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_)
    ) {
        kind.materialize_vec();
    }
    match kind {
        ElementsKind::PackedI32(data) => {
            if len <= data.len() {
                data.truncate(len);
            } else {
                grow_dense(kind, len)?;
            }
            Ok(false)
        }
        ElementsKind::PackedF64(data) => {
            if len <= data.len() {
                data.truncate(len);
            } else {
                grow_dense(kind, len)?;
            }
            Ok(false)
        }
        ElementsKind::PackedValues(data) => {
            grow_dense_values(data, len)?;
            Ok(false)
        }
        ElementsKind::Sparse(map) => {
            map.shrink(length);
            Ok(false)
        }
        ElementsKind::Empty => Ok(length > 0),
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => unreachable!(),
    }
}

fn grow_dense(kind: &mut ElementsKind, len: usize) -> R<()> {
    kind.promote_to_values();
    if let ElementsKind::PackedValues(values) = kind {
        grow_dense_values(values, len)?;
    }
    Ok(())
}

pub(super) fn get_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
) -> R<Value> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Proxy
    {
        let atom = index_atom(vm, index);
        return crate::builtins::proxy::proxy_get(vm, host, id, atom, target);
    }
    if index <= i32::MAX as u64 {
        return get_element(vm, host, target, index_key(index));
    }
    let atom = index_atom(vm, index);
    get_property(vm, host, target, atom)
}

/// Truncates a relative index argument to an integer, with `default` for `undefined`.
fn integer_index(vm: &mut Vm, host: Host<'_>, value: Value, default: i64) -> R<i64> {
    if value.is_undefined() {
        return Ok(default);
    }
    if let Some(int) = value.as_i32() {
        return Ok(i64::from(int));
    }
    let number = to_num(vm, host, value)?;
    if number.is_nan() {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(if number > 0.0 { i64::MAX } else { i64::MIN / 2 });
    }
    Ok(math::trunc(number) as i64)
}

pub(super) fn relative_index(vm: &mut Vm, host: Host<'_>, value: Value, len: u64) -> R<i64> {
    let truncated = integer_index(vm, host, value, 0)?;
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
    let truncated = integer_index(vm, host, value, default as i64)?;
    let index = if truncated < 0 {
        truncated.saturating_add(len as i64)
    } else {
        truncated
    };
    Ok(index.clamp(0, len as i64) as u64)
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
        ElementsKind::InlineValue(value) => vm.root_temp(*value),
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
        if matches!(kind, ElementsKind::Empty) {
            return Ok(value);
        }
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
    let mut slot = vm.heap.elements.get_mut(elements)?;
    Some((
        elements,
        core::mem::replace(&mut *slot, ElementsKind::Empty),
    ))
}

pub(super) fn restore_kind(vm: &mut Vm, elements: ElementsId, kind: ElementsKind) {
    if let Some(mut slot) = vm.heap.elements.get_mut(elements) {
        *slot = kind;
    }
}

fn dense_add(vm: &mut Vm, id: ObjectId, args: &[Value], prepend: bool) -> R<Option<u32>> {
    let Ok(count32) = u32::try_from(args.len()) else {
        return Ok(None);
    };
    let len = array_len(vm, id);
    if prepend {
        vm.charge_work(u64::from(len) + u64::from(count32))?;
    }
    let Some(total) = len.checked_add(count32) else {
        return Ok(None);
    };
    if total > MAX_DENSE_ARRAY_LEN {
        return Ok(None);
    }
    let (start, count) = if prepend { (0, total) } else { (len, count32) };
    if !proto_range_clear(vm, id, start, count) {
        return Ok(None);
    }
    let Some(elements) = ensure_elements(vm, id) else {
        return Ok(None);
    };
    let result = if prepend || count32 != 1 {
        vm.heap.elements.with_mut(elements, |kind| {
            if prepend {
                array_ops::unshift_dense(kind, args)
            } else {
                array_ops::push_dense(kind, args)
            }
        })
    } else {
        vm.heap
            .elements
            .with_mut_at(elements, len, |kind| array_ops::push_dense(kind, args))
    };
    Ok(result.flatten())
}

fn add_ends(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    prepend: bool,
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let count = args.len() as u64;
        if let Some(id) = this.as_object().filter(|&id| dense_mutable(vm, id))
            && let Some(len) = dense_add(vm, id, args, prepend)?
        {
            return Ok(Value::from_number(f64::from(len)));
        }
        let len = length_of(vm, host, this)?;
        let new_len = len
            .checked_add(count)
            .filter(|&value| value <= MAX_SAFE_LENGTH)
            .ok_or_else(|| err(ErrorKind::TypeError, "Invalid array length"))?;
        if prepend && count > 0 {
            for from in (0..len).rev() {
                copy_position(vm, host, this, from, from + count)?;
            }
        }
        let base = if prepend { 0 } else { len };
        for (offset, &value) in args.iter().enumerate() {
            put_at(vm, host, this, base + offset as u64, value)?;
        }
        write_length(vm, host, this, new_len)?;
        Ok(Value::from_number(new_len as f64))
    })
}

fn array_push(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    add_ends(vm, host, this, args, false)
}

fn array_unshift(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    add_ends(vm, host, this, args, true)
}

fn array_pop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        // Only the last element matters. Looking for holes in all of them would make emptying an
        // array quadratic.
        if let Some(id) = this.as_object().filter(|&id| dense_mutable(vm, id))
            && let Some(elements) = vm.heap.elements_of(id)
            && vm.heap.elements.get(elements).is_some_and(|kind| {
                !matches!(kind, ElementsKind::Sparse(_))
                    && kind
                        .get(kind.len().saturating_sub(1))
                        .is_none_or(|item| !item.is_empty())
            })
            && let Some(mut kind) = vm.heap.elements.get_mut_to_pop(elements)
        {
            return Ok(array_ops::pop_dense(&mut kind).unwrap_or(Value::UNDEFINED));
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
        if let Some(id) = shiftable(vm, this, len)?
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements)
        {
            return Ok(array_ops::shift_dense(&mut kind).unwrap_or(Value::UNDEFINED));
        }
        if len == 0 {
            write_length(vm, host, this, 0)?;
            return Ok(Value::UNDEFINED);
        }
        let first = get_at(vm, host, this, 0)?;
        vm.root_temp(first);
        for index in 1..len {
            copy_position(vm, host, this, index, index - 1)?;
        }
        delete_at(vm, host, this, len - 1)?;
        write_length(vm, host, this, len - 1)?;
        Ok(first)
    })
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
            && let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements)
            && array_ops::reverse_dense(&mut kind)
        {
            return Ok(this);
        }
        let mut lower = 0u64;
        let middle = len / 2;
        while lower < middle {
            let iter_roots = vm.heap.roots.len();
            let upper = len - 1 - lower;
            let low = present_at(vm, host, this, lower)?;
            if let Some(value) = low {
                vm.root_temp(value);
            }
            let high = present_at(vm, host, this, upper)?;
            if let Some(value) = high {
                vm.root_temp(value);
            }
            if let Some(high) = high {
                put_at(vm, host, this, lower, high)?;
            } else if low.is_some() {
                delete_at(vm, host, this, lower)?;
            }
            if let Some(low) = low {
                put_at(vm, host, this, upper, low)?;
            } else if high.is_some() {
                delete_at(vm, host, this, upper)?;
            }
            vm.heap.roots.truncate(iter_roots);
            lower += 1;
        }
        Ok(this)
    })
}

/// Packs large full-range numeric fills into unboxed storage with exact `has_values` tracking.
/// Kept cold and out of line so short fills preserve `array_fill`'s compact in-place fast path.
#[cold]
#[inline(never)]
fn fill_dense_large(vm: &mut Vm, elements: ElementsId, start: u32, end: u32, value: Value) -> bool {
    let count = end - start;
    if count >= 16384 && value.is_number() {
        let bytes = (count as usize).saturating_mul(core::mem::size_of::<f64>());
        vm.heap.ensure_room_below(bytes);
    }
    vm.heap
        .elements
        .with_mut(elements, |kind| {
            array_ops::fill_dense_pack(kind, start, end, value)
        })
        .unwrap_or(false)
}

#[inline(never)]
pub(crate) fn fill_fast(vm: &mut Vm, window: usize, argc: u8) -> Value {
    let Some(&this) = vm.regs.get(window + 1) else {
        return Value::EMPTY;
    };
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags
            & (FLAG_EXTENSIBLE | FLAG_FROZEN | FLAG_SEALED | FLAG_SHARED_ELEMENTS | FLAG_IS_PROTO)
            != FLAG_EXTENSIBLE
        || !crate::vm::inherits_no_index(vm, header.proto)
    {
        return Value::EMPTY;
    }
    let value = if argc >= 1 {
        vm.regs.get(window + 2).copied().unwrap_or(Value::UNDEFINED)
    } else {
        Value::UNDEFINED
    };
    let Some(elements) = vm.heap.elements_of(id) else {
        return this;
    };
    let len = {
        let Some(kind) = vm.heap.elements.get(elements) else {
            return Value::EMPTY;
        };
        if matches!(kind, ElementsKind::Sparse(_)) {
            return Value::EMPTY;
        }
        kind.len()
    };
    let normalize = |v: Value, default: u32| -> Option<u32> {
        if v.is_undefined() {
            return Some(default);
        }
        let n = v.as_i32()?;
        if n >= 0 {
            Some((n as u32).min(len))
        } else {
            let shifted = i64::from(len) + i64::from(n);
            Some(if shifted <= 0 { 0 } else { shifted as u32 })
        }
    };
    let start = if argc >= 2 {
        let Some(v) = vm.regs.get(window + 3).copied() else {
            return Value::EMPTY;
        };
        let Some(s) = normalize(v, 0) else {
            return Value::EMPTY;
        };
        s
    } else {
        0
    };
    let end = if argc >= 3 {
        let Some(v) = vm.regs.get(window + 4).copied() else {
            return Value::EMPTY;
        };
        let Some(e) = normalize(v, len) else {
            return Value::EMPTY;
        };
        e
    } else {
        len
    };
    if start >= end {
        return this;
    }
    if vm.fuel != u64::MAX && !vm.try_charge_work(end - start) {
        return Value::EMPTY;
    }
    if end - start >= array_ops::PACK_FILL_MIN_LEN as u32 {
        if fill_dense_large(vm, elements, start, end, value) {
            return this;
        }
        return Value::EMPTY;
    }
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
        return Value::EMPTY;
    };
    if array_ops::fill_dense(&mut kind, start, end, value) {
        this
    } else {
        Value::EMPTY
    }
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
            && this
                .as_object()
                .is_some_and(|id| u64::from(array_len(vm, id)) == len)
            && let Some(id) = charged_dense_range(vm, this, end - start, 0..0)?
            && proto_range_clear(vm, id, start32, end32 - start32)
            && let Some(elements) = vm.heap.elements_of(id)
            && if end32 - start32 >= array_ops::PACK_FILL_MIN_LEN as u32 {
                fill_dense_large(vm, elements, start32, end32, value)
            } else if let Some(mut kind) = vm.heap.elements.get_mut(elements) {
                array_ops::fill_dense(&mut kind, start32, end32, value)
            } else {
                false
            }
        {
            return Ok(this);
        }
        for index in start..end {
            put_at(vm, host, this, index, value)?;
        }
        Ok(this)
    })
}

#[optimize(size)]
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
        let touched = start.min(target)..start.max(target) + count;
        if let (Ok(start32), Ok(target32), Ok(count32)) = (
            u32::try_from(start),
            u32::try_from(target),
            u32::try_from(count),
        ) && let Some(id) = charged_dense_range(vm, this, count, touched)?
            && let Some(elements) = vm.heap.elements_of(id)
            && let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements)
            && array_ops::copy_within_dense(&mut kind, start32, target32, count32)
        {
            return Ok(this);
        }
        let backward = start < target && target < start + count;
        for step in 0..count {
            let offset = if backward { count - 1 - step } else { step };
            copy_position(vm, host, this, start + offset, target + offset)?;
        }
        Ok(this)
    })
}

pub(super) fn copy_position(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_value: Value,
    from: u64,
    to: u64,
) -> R<()> {
    match present_at(vm, host, target_value, from)? {
        Some(value) => put_at(vm, host, target_value, to, value),
        None => delete_at(vm, host, target_value, to),
    }
}
