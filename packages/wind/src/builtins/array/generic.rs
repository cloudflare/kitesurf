// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generic helpers shared by `Array.prototype` methods: `ToObject`,
//! index-aware `[[HasProperty]]`, strict `[[Set]]`/`[[Delete]]`, and species.

use crate::atom::Atom;
use crate::builtins::object::{Desc, KeyKind, define_data, define_own, element_value, own_entry};
use crate::builtins::number::is_construct_call;
use crate::builtins::{boxed_string, proxy};
use crate::builtins::symbol::SYMBOL_SPECIES;
use crate::builtins::{
    R, array_len, array_with_len_proto, ensure_elements, err, make_array_owned_proto,
};
use crate::error::ErrorKind;
use crate::heap::{
    DenseView, ElementsKind, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, FLAG_SHARED_ELEMENTS,
    ObjectKind, ObjHeader,
};
use crate::host::{HostHooks, PropDesc};
use crate::platform::math;
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use crate::vm::property::bump_proto_if_needed;
use crate::vm::property_errors;
use crate::vm::{ELEMENT_ACCESS_WORK, Vm, construct_value_inner, get_property};

use super::index_key;

/// Returns the dense elements of a plain array, or of an unmapped `arguments` object, whose own
/// data `length` matches the count in that storage. Nothing else can be read element by element
/// without the property protocol.
#[inline(always)]
pub(super) fn slice_source_elements(vm: &Vm, value: Value) -> Option<Option<ElementsId>> {
    if let Some(elements) = super::concat::plain_array_elements(vm, value) {
        return Some(elements);
    }
    slice_source_elements_other(vm, value)
}

#[cold]
#[inline(never)]
fn slice_source_elements_other(vm: &Vm, value: Value) -> Option<Option<ElementsId>> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.shape == ShapeId::DICT
        || header.shape == ShapeId::PROXY
    {
        return None;
    }
    let len = header
        .elements
        .map_or(0, |elements| vm.heap.elements.len(elements));
    let entry = own_entry(vm, id, Atom::LENGTH)?;
    if entry.flags.is_accessor()
        || len > i32::MAX as u32
        || entry.value.as_i32() != Some(len as i32)
    {
        return None;
    }
    Some(header.elements)
}

/// Returns true when `value` is callable, unwrapping live proxies.
pub(super) fn is_callable(vm: &Vm, value: Value) -> bool {
    proxy::is_callable_value(vm, value)
}

/// Interns an array index as its property key atom.
pub(super) fn index_atom(vm: &mut Vm, index: u64) -> Atom {
    vm.atoms.intern_u64(index)
}

/// Looks up an array index atom without interning it, so sparse probes leak no atoms.
fn index_lookup(vm: &Vm, index: u64) -> Option<Atom> {
    let mut buf = [0u8; 20];
    let text = crate::atom::format_u64(index, &mut buf);
    vm.atoms.find_bytes(text.as_bytes())
}

/// ECMA-262 `ToObject`: wraps primitives in an ordinary object with the
/// matching intrinsic prototype, and rejects `null`/`undefined`.
pub(super) fn to_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Value> {
    if value.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert undefined or null to object",
        ));
    }
    let object = if value.is_object() {
        value
    } else {
        crate::builtins::number::box_primitive(vm, host, value)?
    };
    if let Some(id) = object.as_object()
        && vm.heap.kind_of(id) == ObjectKind::BoxedString
    {
        boxed_string::store_characters(vm, id)?;
    }
    Ok(object)
}

fn is_proxy_header(header: ObjHeader) -> bool {
    header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY
}

fn own_has_atom(vm: &Vm, header: ObjHeader, atom: Atom) -> bool {
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|dict| dict.contains_key(atom));
    }
    vm.heap.shapes.lookup(header.shape, atom).is_some()
}

fn own_has_element(vm: &Vm, id: ObjectId, header: ObjHeader, index: u64) -> bool {
    let Ok(index) = u32::try_from(index) else {
        return false;
    };
    if crate::vm::arguments::is_mapped(vm, id, index) || boxed_string::has_character(vm, id, index)
    {
        return true;
    }
    vm.heap.array_elem_get(id, &header, index).is_some()
}

/// Implements `HasProperty` for an array index, including dense elements,
/// dictionary/shape slots, proxies, typed arrays, and the prototype chain.
pub(super) fn has_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
) -> R<bool> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    if let Some(string_id) = target.as_string() {
        return Ok(index < u64::from(vm.heap.strings.len(string_id)));
    }
    let Some(start) = target.as_object() else {
        return Ok(false);
    };
    let mut cursor = Some(start);
    while let Some(id) = cursor {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            let atom = index_atom(vm, index);
            return crate::vm::has_property(vm, host, Value::from_object(id), atom);
        }
        if is_proxy_header(header) {
            let atom = index_atom(vm, index);
            return proxy::proxy_has(vm, host, id, atom);
        }
        if header.kind == ObjectKind::TypedArray {
            let value = get_property(vm, host, Value::from_object(id), Atom::LENGTH)?;
            if let Some(length) = value.as_f64()
                && (index as f64) < length
            {
                return Ok(true);
            }
            cursor = header.proto;
            continue;
        }
        if own_has_element(vm, id, header, index) {
            return Ok(true);
        }
        if header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && crate::vm::inherits_no_index(vm, header.proto)
        {
            return Ok(false);
        }
        if let Some(atom) = index_lookup(vm, index)
            && own_has_atom(vm, header, atom)
        {
            return Ok(true);
        }
        cursor = header.proto;
    }
    Ok(false)
}

/// Reads an own element of an array or of an ordinary object such as `arguments`, which keeps
/// its elements in the same dense storage. Any step of a loop may change it, so this decides anew
/// each time, but with one lookup where `has_at` and `get_at` need two.
#[inline]
fn own_element(vm: &Vm, target: Value, index: u64) -> Option<Value> {
    let id = target.as_object()?;
    let header = vm.heap.header(id);
    if !matches!(header.kind, ObjectKind::Array | ObjectKind::Ordinary)
        || header.shape == ShapeId::PROXY
    {
        return None;
    }
    element_value(vm, id, u32::try_from(index).ok()?)
}

/// Reads an element that `HasProperty` finds, and returns `None` for a hole. Both ways spend
/// the same fuel, so the limit does not depend on how an array is stored.
#[inline]
pub(crate) fn present_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
) -> R<Option<Value>> {
    if let Some(id) = target.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Proxy
    {
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        let atom = index_atom(vm, index);
        if !proxy::proxy_has(vm, host, id, atom)? {
            return Ok(None);
        }
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        return proxy::proxy_get(vm, host, id, atom, target).map(Some);
    }
    if let Some(value) = own_element(vm, target, index) {
        vm.charge_work(2 * ELEMENT_ACCESS_WORK)?;
        return Ok(Some(value));
    }
    if !has_at(vm, host, target, index)? {
        return Ok(None);
    }
    super::get_at(vm, host, target, index).map(Some)
}

/// Reads an element for a method that treats a hole as `undefined`. The object `{ length: n }`
/// only tells `Array.from` how often to call its function, and has nothing to look up.
#[inline]
pub(crate) fn value_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
) -> R<Value> {
    let known = match own_element(vm, target, index) {
        None if is_only_length(vm, target) => Some(Value::UNDEFINED),
        element => element,
    };
    match known {
        Some(value) => vm.charge_work(ELEMENT_ACCESS_WORK).map(|()| value),
        None => super::get_at(vm, host, target, index),
    }
}

fn is_only_length(vm: &mut Vm, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    let shape = vm.heap.shapes.shape(header.shape);
    header.kind == ObjectKind::Ordinary
        && shape.is_some_and(|shape| shape.prop_count() == 1 && shape.last_atom() == Atom::LENGTH)
        && header
            .elements
            .is_none_or(|elements| vm.heap.elements.len(elements) == 0)
        && crate::vm::inherits_no_index(vm, header.proto)
}

fn proto_set_chain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    target: Value,
    index: u64,
    lookup: Option<Atom>,
    value: Value,
) -> R<bool> {
    let mut cursor = vm.heap.header(id).proto;
    while let Some(proto) = cursor {
        let header = vm.heap.header(proto);
        if header.kind == ObjectKind::Host {
            return Ok(false);
        }
        if is_proxy_header(header) {
            let atom = lookup.unwrap_or_else(|| index_atom(vm, index));
            let allowed = proxy::proxy_set(vm, host, proto, atom, value, target)?;
            if !allowed {
                return Err(property_errors::refused_by_proxy(vm, "set", atom));
            }
            return Ok(true);
        }
        if let Some(atom) = lookup
            && let Some(entry) = own_entry(vm, proto, atom)
        {
            if entry.flags.is_accessor() {
                if !is_callable(vm, entry.setter) {
                    return Err(property_errors::read_only(vm, target, atom));
                }
                vm.call_value(entry.setter, target, &[value], host)?;
                return Ok(true);
            }
            if !entry.flags.is_writable() {
                return Err(property_errors::read_only(vm, target, atom));
            }
            return Ok(false);
        }
        if own_has_element(vm, proto, header, index) {
            if header.flags & FLAG_FROZEN != 0 || header.kind == ObjectKind::BoxedString {
                let atom = lookup.unwrap_or_else(|| index_atom(vm, index));
                return Err(property_errors::read_only(vm, target, atom));
            }
            return Ok(false);
        }
        cursor = header.proto;
    }
    Ok(false)
}

fn bump_dict_array_length(vm: &mut Vm, id: ObjectId, index: u64) {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DICT {
        return;
    }
    let atom = Atom::LENGTH;
    let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux) else {
        return;
    };
    let Some(entry) = dict.get_mut(atom) else {
        return;
    };
    if entry.flags.is_accessor() || !entry.flags.is_writable() {
        return;
    }
    let current = entry
        .value
        .as_f64()
        .or_else(|| entry.value.as_i32().map(f64::from))
        .unwrap_or(0.0);
    if index as f64 >= current {
        entry.value = Value::from_number((index + 1) as f64);
    }
}

/// Returns whether an array's `length` property is currently writable. A reserved shape keeps
/// the implicit writable length, so only dictionaries and transitioned shapes can store one.
pub(super) fn array_length_writable(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.flags & FLAG_FROZEN != 0 {
        return false;
    }
    if header.shape.is_reserved() && header.shape != ShapeId::DICT {
        return true;
    }
    own_entry(vm, id, Atom::LENGTH).is_none_or(|entry| entry.flags.is_writable())
}

/// Returns true when an array can take dense-storage mutations directly.
pub(super) fn dense_mutable(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Array
        && header.shape != ShapeId::DICT
        && header.flags
            & (FLAG_FROZEN
                | FLAG_SEALED
                | FLAG_IS_PROTO
                | FLAG_SHARED_ELEMENTS
                | crate::heap::FLAG_INLINE_ELEMENTS)
            == 0
        && header.is_extensible()
        && array_length_writable(vm, id)
}

/// Returns true when an array's elements storage contains a hole.
pub(super) fn elements_have_holes(vm: &Vm, id: ObjectId) -> bool {
    range_has_holes(vm, id, 0..u64::MAX)
}

/// Returns true when `range` contains a hole, or when the storage is sparse.
fn range_has_holes(vm: &Vm, id: ObjectId, range: core::ops::Range<u64>) -> bool {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let len = u64::from(header.aux_u32);
        let (start, end) = (range.start.min(len) as usize, range.end.min(len) as usize);
        return (start..end).any(|i| vm.heap.array_elem_get(id, &header, i as u32).is_none());
    }
    let Some(kind) = vm
        .heap
        .elements_of(id)
        .and_then(|elements| vm.heap.elements.get(elements))
    else {
        return false;
    };
    match kind.as_dense() {
        None => true,
        Some(DenseView::Values(data)) => {
            let end = range.end.min(data.len() as u64) as usize;
            let start = range.start.min(end as u64) as usize;
            data[start..end].iter().any(|value| value.is_empty())
        }
        Some(_) => false,
    }
}

/// Returns a mutable dense array without holes after charging the `units` its fast path does;
/// the generic fallback is charged per element access instead.
pub(super) fn charged_dense(vm: &mut Vm, target: Value, units: u64) -> R<Option<ObjectId>> {
    charged_dense_range(vm, target, units, 0..u64::MAX)
}

/// Unshares a mutable shared array before a dense mutator runs its fast path.
/// Cold because ordinary arrays never carry the shared flag.
#[cold]
#[inline(never)]
fn unshare_shared_array(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape == ShapeId::DICT
        || header.flags & (FLAG_SHARED_ELEMENTS | crate::heap::FLAG_INLINE_ELEMENTS) == 0
        || header.flags & (FLAG_FROZEN | FLAG_SEALED) != 0
        || !header.is_extensible()
        || !array_length_writable(vm, id)
    {
        return false;
    }
    vm.heap.own_elements(id);
    dense_mutable(vm, id)
}

/// Like `charged_dense`, for an operation that touches only the elements in `range`. Looking for
/// holes in the others would make each small change to a long array linear.
pub(super) fn charged_dense_range(
    vm: &mut Vm,
    target: Value,
    units: u64,
    range: core::ops::Range<u64>,
) -> R<Option<ObjectId>> {
    let Some(id) = target.as_object() else {
        return Ok(None);
    };
    if !dense_mutable(vm, id) {
        if !unshare_shared_array(vm, id) || range_has_holes(vm, id, range) {
            return Ok(None);
        }
    } else if range_has_holes(vm, id, range) {
        return Ok(None);
    }
    vm.charge_work(units)?;
    Ok(Some(id))
}

/// An array whose elements can move down together. Holes move like values when no prototype has
/// an element that would show through them.
pub(super) fn shiftable(vm: &mut Vm, target: Value, len: u64) -> R<Option<ObjectId>> {
    if let Some(id) = target.as_object()
        && crate::vm::inherits_no_index(vm, vm.heap.header(id).proto)
        && dense_mutable(vm, id)
        && let Some(elements) = vm.heap.elements_of(id)
        && !matches!(
            vm.heap.elements.get(elements),
            Some(ElementsKind::Sparse(_))
        )
    {
        vm.charge_work(len)?;
        return Ok(Some(id));
    }
    charged_dense(vm, target, len)
}

/// Returns true when no prototype in `target`'s chain has an own property at
/// `index`, so a dense write can skip `[[Set]]` prototype interception.
pub(super) fn proto_index_clear(vm: &mut Vm, id: ObjectId, index: u64) -> bool {
    let atom = index_lookup(vm, index);
    let mut cursor = vm.heap.header(id).proto;
    while let Some(proto) = cursor {
        let header = vm.heap.header(proto);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            || header.shape == ShapeId::PROXY
        {
            return false;
        }
        if own_has_element(vm, proto, header, index)
            || atom.is_some_and(|atom| own_has_atom(vm, header, atom))
        {
            return false;
        }
        cursor = header.proto;
    }
    true
}

/// Returns true when no prototype on `id`'s chain can intercept any dense index.
fn proto_chain_clear(vm: &Vm, id: ObjectId) -> bool {
    let mut cursor = vm.heap.header(id).proto;
    while let Some(proto) = cursor {
        let header = vm.heap.header(proto);
        if matches!(
            header.kind,
            ObjectKind::Host | ObjectKind::Proxy | ObjectKind::BoxedString
        ) || header.shape == ShapeId::PROXY
        {
            return false;
        }
        // Elements come before the dictionary scan: Array.prototype is a
        // dictionary (about 40 methods) and can still hold elements.
        if let Some(elements) = header.elements
            && vm
                .heap
                .elements
                .get(elements)
                .is_some_and(|kind| !kind.is_empty())
        {
            return false;
        }
        if header.kind == ObjectKind::Array
            && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
            && header.aux_u32 > 0
        {
            return false;
        }
        if header.shape == ShapeId::DICT {
            let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
                return false;
            };
            if dict.iter().any(|entry| {
                vm.atoms
                    .resolve(entry.atom)
                    .and_then(crate::builtins::object::parse_index_string)
                    .is_some()
            }) {
                return false;
            }
        }
        cursor = header.proto;
    }
    true
}

/// Returns true when every index in `[start, start + count)` has no prototype
/// property that would intercept a dense element creation.
pub(super) fn proto_range_clear(vm: &mut Vm, id: ObjectId, start: u32, count: u32) -> bool {
    if count == 0 {
        return true;
    }
    let proto = vm.heap.header(id).proto;
    if crate::vm::inherits_no_index(vm, proto) {
        return true;
    }
    if count > 8 && proto_chain_clear(vm, id) {
        return true;
    }
    for offset in 0..count {
        let Some(index) = start.checked_add(offset) else {
            return false;
        };
        if !proto_index_clear(vm, id, u64::from(index)) {
            return false;
        }
    }
    true
}

/// Implements `Set(O, Pk, V, true)` for an array index.
pub(super) fn put_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
    value: Value,
) -> R<()> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    let Some(id) = target.as_object() else {
        return Err(err(ErrorKind::TypeError, "cannot set array element"));
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Proxy {
        let atom = index_atom(vm, index);
        if !proxy::proxy_set(vm, host, id, atom, value, target)? {
            return Err(property_errors::refused_by_proxy(vm, "set", atom));
        }
        return Ok(());
    }
    if matches!(
        header.kind,
        ObjectKind::Host | ObjectKind::TypedArray | ObjectKind::Arguments | ObjectKind::BoxedString
    ) || is_proxy_header(header)
    {
        return match crate::vm::set_element(vm, host, target, index_key(index), value, true)? {
            true => Ok(()),
            false => Err(err(ErrorKind::TypeError, "cannot set array element")),
        };
    }
    let element_slot = u32::try_from(index)
        .ok()
        .filter(|_| !(header.kind == ObjectKind::Array && index >= u64::from(u32::MAX)));
    if header.kind == ObjectKind::Array && index >= u64::from(u32::MAX) {
        let lookup = index_lookup(vm, index);
        let exists = lookup.is_some_and(|atom| own_entry(vm, id, atom).is_some());
        if !exists && !header.is_extensible() {
            let atom = lookup.unwrap_or_else(|| index_atom(vm, index));
            return Err(property_errors::not_extensible(vm, atom));
        }
        let atom = lookup.unwrap_or_else(|| index_atom(vm, index));
        if !crate::vm::set_property(vm, host, target, atom, value, true)? {
            return Err(err(ErrorKind::TypeError, "cannot set array element"));
        }
        return Ok(());
    }
    if own_has_element(vm, id, header, index) {
        if header.flags & FLAG_FROZEN != 0 {
            let atom = index_atom(vm, index);
            return Err(property_errors::read_only(vm, target, atom));
        }
        if let Some(slot) = element_slot
            && let Some(elements) = vm.heap.own_elements(id)
        {
            vm.heap.elements.set_elem(elements, slot, value);
            bump_proto_if_needed(vm, id);
        }
        return Ok(());
    }
    let lookup = index_lookup(vm, index);
    if let Some(atom) = lookup
        && own_entry(vm, id, atom).is_some()
    {
        if crate::vm::set_property(vm, host, target, atom, value, true)? {
            return Ok(());
        }
        return Err(err(ErrorKind::TypeError, "cannot set array element"));
    }
    if proto_set_chain(vm, host, id, target, index, lookup, value)? {
        return Ok(());
    }
    if !header.is_extensible() {
        let atom = index_atom(vm, index);
        return Err(property_errors::not_extensible(vm, atom));
    }
    if header.kind == ObjectKind::Array {
        if index >= u64::from(array_len(vm, id)) && !array_length_writable(vm, id) {
            return Err(err(ErrorKind::TypeError, "cannot set array length"));
        }
        if let Some(slot) = element_slot
            && let Some(elements) = ensure_elements(vm, id)
        {
            vm.heap.elements.set_elem(elements, slot, value);
            bump_proto_if_needed(vm, id);
            bump_dict_array_length(vm, id, index);
            return Ok(());
        }
    }
    let atom = index_atom(vm, index);
    if crate::vm::set_property(vm, host, target, atom, value, true)? {
        return Ok(());
    }
    Err(err(ErrorKind::TypeError, "cannot set array element"))
}

fn clear_element(kind: &mut ElementsKind, index: u32) {
    if matches!(
        kind,
        ElementsKind::PackedI32(_)
            | ElementsKind::PackedF64(_)
            | ElementsKind::InlineI32 { .. }
            | ElementsKind::InlineValue(_)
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

fn delete_or_throw(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, atom: Atom) -> R<()> {
    if crate::vm::delete_property(vm, host, target, atom)? {
        Ok(())
    } else {
        Err(property_errors::not_deletable(vm, target, atom))
    }
}

/// Implements `DeletePropertyOrThrow(O, Pk)` for an array index.
pub(super) fn delete_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
) -> R<()> {
    vm.charge_work(ELEMENT_ACCESS_WORK)?;
    let Some(id) = target.as_object() else {
        return Ok(());
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::TypedArray {
        return Ok(());
    }
    if header.kind == ObjectKind::Proxy {
        let atom = index_atom(vm, index);
        if !proxy::proxy_delete_property(vm, host, id, atom)? {
            return Err(property_errors::not_deletable(vm, target, atom));
        }
        return Ok(());
    }
    let dense = own_has_element(vm, id, header, index);
    if matches!(
        header.kind,
        ObjectKind::Host | ObjectKind::Arguments | ObjectKind::BoxedString
    ) || is_proxy_header(header)
        || (!dense && index_lookup(vm, index).is_some_and(|atom| own_entry(vm, id, atom).is_some()))
    {
        let atom = index_atom(vm, index);
        return delete_or_throw(vm, host, target, atom);
    }
    if dense {
        if header.flags & (FLAG_SEALED | FLAG_FROZEN) != 0 {
            let atom = index_atom(vm, index);
            return Err(property_errors::not_deletable(vm, target, atom));
        }
        if let Ok(slot) = u32::try_from(index)
            && let Some(elements) = vm.heap.own_elements(id)
        {
            if let Some(mut kind) = vm.heap.elements.get_mut(elements) {
                clear_element(&mut kind, slot);
            }
            bump_proto_if_needed(vm, id);
        }
    }
    Ok(())
}

/// Implements `CreateDataPropertyOrThrow(O, Pk, V)` for an array index.
pub(super) fn create_data_property_or_throw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u64,
    value: Value,
) -> R<()> {
    let Some(id) = target.as_object() else {
        return Err(err(ErrorKind::TypeError, "result is not an object"));
    };
    let header = vm.heap.header(id);
    // An array without named properties has no index among them. Most results are such arrays,
    // and turning every index into a name costs more than the write.
    let atom = (header.shape != ShapeId::DENSE_ARRAY).then(|| index_atom(vm, index));
    if !is_proxy_header(header)
        && header.kind == ObjectKind::Array
        && header.shape != ShapeId::DICT
        && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO) == 0
        && header.is_extensible()
        && index < u64::from(u32::MAX)
        && !atom.is_some_and(|atom| own_has_atom(vm, header, atom))
        && let Ok(slot) = u32::try_from(index)
        && let Some(elements) = ensure_elements(vm, id)
    {
        vm.heap.elements.set_elem(elements, slot, value);
        return Ok(());
    }
    let atom = atom.unwrap_or_else(|| index_atom(vm, index));
    let defined = if is_proxy_header(header) {
        let desc = PropDesc::data(value, true, true, true);
        proxy::proxy_define_own_property(vm, host, id, atom, &desc)?
    } else if let Ok(slot) = u32::try_from(index)
        && own_entry(vm, id, atom).is_none()
    {
        define_own(
            vm,
            host,
            id,
            KeyKind::Index(slot),
            &Desc::data(value, PropertyFlags::DEFAULT),
        )?
    } else {
        define_data(vm, id, atom, value, PropertyFlags::DEFAULT)?
    };
    if defined {
        bump_dict_array_length(vm, id, index);
        return Ok(());
    }
    Err(err(
        ErrorKind::TypeError,
        "cannot define array result property",
    ))
}

/// Computes `ArraySpeciesCreate(original, len)` and constructs the result, rooting a
/// custom one. `None` means the caller builds a plain Array.
pub(crate) fn species_create(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    original: Value,
    len: u64,
) -> R<Option<Value>> {
    if makes_plain_arrays(vm, original) {
        return plain_array_result(len);
    }
    // A host array's constructor is another realm's %Array%, which the spec ignores.
    let target = super::proxy_target(vm, original)?;
    if !target.is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Array) {
        return plain_array_result(len);
    }
    let constructor_atom = Atom::CONSTRUCTOR;
    let mut ctor = get_property(vm, host, original, constructor_atom)?;
    if is_foreign_array_constructor(vm, host, ctor)
        || (is_construct_call(vm, ctor, super::array_ctor) && array_species_is_default(vm))
    {
        return plain_array_result(len);
    }
    if ctor.is_object() {
        let species_atom = Atom::from_symbol(SYMBOL_SPECIES);
        ctor = get_property(vm, host, ctor, species_atom)?;
        if ctor.is_null() {
            ctor = Value::UNDEFINED;
        }
    }
    if ctor.is_undefined() || is_construct_call(vm, ctor, super::array_ctor) {
        return plain_array_result(len);
    }
    let target = construct_value_inner(vm, host, ctor, &[Value::from_number(len as f64)])?;
    vm.root_temp(target);
    Ok(Some(target))
}

/// Returns the default Array result, rejecting lengths past the spec array limit.
fn plain_array_result(len: u64) -> R<Option<Value>> {
    if len > u64::from(u32::MAX) {
        return Err(err(ErrorKind::RangeError, "Invalid array length"));
    }
    Ok(None)
}

fn is_foreign_array_constructor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Host && host.host_is_array_constructor(vm, header.host_handle())
}

/// Returns whether `Array.prototype.constructor` and `Array[Symbol.species]` are unchanged.
/// Tests the epoch-cached bit in `vm.array_iteration`; writes to either holder clear it.
#[inline]
pub(crate) fn array_species_is_default(vm: &mut Vm) -> bool {
    crate::vm::array_species_intact(vm)
}

/// Returns whether default array species and `Symbol.isConcatSpreadable` are unchanged.
/// Tracked separately so prototype or spreadable edits leave species fast paths intact.
#[inline]
pub(super) fn array_concat_is_default(vm: &mut Vm) -> bool {
    crate::vm::array_concat_intact(vm)
}

/// Computes the species and concat integrity bits for `vm.array_iteration` on epoch miss.
/// Returns the intrinsic `Array` constructor when found so the caller keeps it watched.
pub(crate) fn check_array_protocol_flags(
    vm: &Vm,
    array_proto: ObjectId,
) -> (u32, Option<ObjectId>) {
    let Some(ctor) = own_entry(vm, array_proto, Atom::CONSTRUCTOR) else {
        return (0, None);
    };
    if ctor.flags.is_accessor() || !is_construct_call(vm, ctor.value, super::array_ctor) {
        return (0, None);
    }
    let Some(ctor_id) = ctor.value.as_object() else {
        return (0, None);
    };
    let Some(species) = own_entry(vm, ctor_id, Atom::from_symbol(SYMBOL_SPECIES)) else {
        return (0, Some(ctor_id));
    };
    if !species.flags.is_accessor()
        || !is_construct_call(vm, species.value, super::array_species_getter)
    {
        return (0, Some(ctor_id));
    }
    let mut flags = crate::vm::ARRAY_SPECIES_INTACT;
    let spreadable = Atom::from_symbol(super::SYMBOL_CONCAT_SPREADABLE);
    if let Some(object_proto) = vm.intrinsics.object_proto
        && vm.heap.proto_of(array_proto) == Some(object_proto)
        && vm.heap.proto_of(object_proto).is_none()
        && own_entry(vm, array_proto, spreadable).is_none()
        && own_entry(vm, object_proto, spreadable).is_none()
    {
        flags |= crate::vm::ARRAY_CONCAT_INTACT;
    }
    (flags, Some(ctor_id))
}

/// Whether `original` is an array that inherits its constructor, and that is still `Array`.
/// Nearly every array is one, and finding that out takes a single lookup.
pub(crate) fn makes_plain_arrays(vm: &mut Vm, original: Value) -> bool {
    let Some(id) = original.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == vm.intrinsics.array_proto
        && array_species_is_default(vm)
}

pub(super) fn array_from_args(vm: &mut Vm, args: &[Value], proto: Option<ObjectId>) -> R<Value> {
    if args.is_empty() {
        return array_with_len_proto(vm, 0, proto);
    }
    if args.len() == 1 {
        if let Some(len) = args[0].as_i32() {
            if len < 0 {
                return Err(err(ErrorKind::RangeError, "Invalid array length"));
            }
            return array_with_len_proto(vm, len as u32, proto);
        }
        if let Some(number) = args[0].as_f64() {
            if !number.is_finite()
                || number < 0.0
                || math::fract(number) != 0.0
                || number > f64::from(u32::MAX)
            {
                return Err(err(ErrorKind::RangeError, "Invalid array length"));
            }
            return array_with_len_proto(vm, number as u32, proto);
        }
    }
    make_array_owned_proto(vm, args.to_vec(), proto)
}

#[cfg(test)]
mod species_tests;
