// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold ordinary-object dictionary, definition, and key-enumeration helpers.

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind, ObjHeader};
use crate::host::{HostHooks, PropDesc};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};

use super::Vm;
use super::property::{
    array_length, atom_key_value, atom_text_is, bump_proto_if_needed, get_property, is_callable,
    read_own_slot, shape_has_prop, type_error, typed_view, write_own_slot,
};

fn shape_chain_props(vm: &Vm, shape: ShapeId) -> Vec<(Atom, u16, PropertyFlags)> {
    let mut entries = Vec::new();
    let mut cursor = shape;
    while cursor.is_dynamic() {
        let Some(data) = vm.heap.shapes.shape(cursor) else {
            break;
        };
        let slot = data.last_slot();
        entries.push((data.last_atom(), slot.offset, slot.flags));
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
    }
    entries.reverse();
    entries
}

fn convert_to_dict(vm: &mut Vm, id: ObjectId) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        return Ok(());
    }
    let props = shape_chain_props(vm, header.shape);
    let mut dict = DictObject::new();
    for (atom, offset, flags) in props {
        let value = read_own_slot(vm, id, header, offset);
        dict.insert(atom, flags, value, Value::UNDEFINED);
    }
    if header.aux != 0 && header.shape.is_dynamic() {
        vm.heap.overflows.free_raw(header.aux);
    }
    let dict_id = vm.heap.alloc_dict(dict);
    let mut next = header;
    next.shape = ShapeId::DICT;
    next.aux = dict_id.raw();
    vm.heap.set_header(id, &next);
    Ok(())
}

fn ensure_dict(vm: &mut Vm, id: ObjectId) -> Result<u32, JsError> {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT {
        convert_to_dict(vm, id)?;
    }
    Ok(vm.heap.header(id).aux)
}

/// Defines an own data property with explicit attributes.
pub(crate) fn define_data_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    flags: PropertyFlags,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let base = vm.enter_roots();
        let key = atom_key_value(vm, atom);
        vm.root_temp(key);
        let desc = PropDesc::data(
            value,
            flags.is_writable(),
            flags.contains(PropertyFlags::ENUMERABLE),
            flags.contains(PropertyFlags::CONFIGURABLE),
        );
        let result = host.host_define_own_prop(vm, header.host_handle(), key, desc);
        vm.exit_roots(base);
        return result;
    }
    if header.shape == ShapeId::PROXY {
        return Err(type_error("Proxy defineProperty is not supported yet"));
    }
    let existing = header.shape != ShapeId::DICT && shape_has_prop(vm, header.shape, atom);
    if header.shape == ShapeId::DICT
        || flags.is_accessor()
        || (flags != PropertyFlags::DEFAULT && existing)
    {
        if existing && flags == PropertyFlags::DEFAULT {
            return update_existing_slot(vm, id, header, atom, value, flags);
        }
        return dict_define(vm, id, atom, flags, value, Value::UNDEFINED);
    }
    if existing {
        return update_existing_slot(vm, id, header, atom, value, flags);
    }
    if header.flags & FLAG_EXTENSIBLE == 0 {
        return Ok(false);
    }
    let next_shape = vm.heap.shapes.transition(header.shape, atom, flags);
    if next_shape == ShapeId::DICT {
        return dict_define(vm, id, atom, flags, value, Value::UNDEFINED);
    }
    let offset = vm
        .heap
        .shapes
        .shape(next_shape)
        .map(|shape| shape.prop_count().saturating_sub(1))
        .unwrap_or(0);
    let mut next_header = header;
    next_header.shape = next_shape;
    vm.heap.set_header(id, &next_header);
    write_own_slot(vm, id, offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(true)
}

/// Defines or merges an own accessor property, storing it in dictionary storage.
pub(crate) fn define_accessor_property(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    getter: Value,
    setter: Value,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT {
        convert_to_dict(vm, id)?;
    }
    let raw = vm.heap.header(id).aux;
    let existing = vm
        .heap
        .dicts
        .get_raw(raw)
        .and_then(|dict| dict.get(atom).copied());
    let (merged_get, merged_set) = match existing {
        Some(entry) if entry.flags.is_accessor() => {
            let get = if getter.is_undefined() {
                entry.value
            } else {
                getter
            };
            let set = if setter.is_undefined() {
                entry.setter
            } else {
                setter
            };
            (get, set)
        }
        _ => (getter, setter),
    };
    let flags = PropertyFlags::DEFAULT.union(PropertyFlags::ACCESSOR);
    dict_define(vm, id, atom, flags, merged_get, merged_set)
}

fn dict_define(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    value: Value,
    setter: Value,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT && shape_has_prop(vm, header.shape, atom) {
        let existing_flags = vm
            .heap
            .shapes
            .lookup(header.shape, atom)
            .map_or(flags, |slot| slot.flags);
        if !existing_flags.contains(PropertyFlags::CONFIGURABLE) && flags != existing_flags {
            return Ok(false);
        }
    }
    let raw = ensure_dict(vm, id)?;
    let Some(dict) = vm.heap.dicts.get_raw_mut(raw) else {
        return Err(type_error("invalid dictionary object"));
    };
    dict.insert(atom, flags, value, setter);
    bump_proto_if_needed(vm, id);
    Ok(true)
}

fn update_existing_slot(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    value: Value,
    flags: PropertyFlags,
) -> Result<bool, JsError> {
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(false);
    };
    if slot.flags != flags && header.flags & FLAG_EXTENSIBLE == 0 {
        return Ok(false);
    }
    if slot.flags != flags {
        return dict_define(vm, id, atom, flags, value, Value::UNDEFINED);
    }
    if !slot.flags.is_writable() {
        return Ok(false);
    }
    write_own_slot(vm, id, slot.offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(true)
}

fn get_dict_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dict_raw: u32,
    recv: Value,
    atom: Atom,
) -> Result<Option<Value>, JsError> {
    let Some(dict) = vm.heap.dicts.get_raw(dict_raw) else {
        return Ok(None);
    };
    let Some(entry) = dict.get(atom).copied() else {
        return Ok(None);
    };
    if entry.flags.is_accessor() {
        let getter = entry.value;
        if is_callable(vm, getter) {
            let value = vm.call_value(getter, recv, &[], host)?;
            return Ok(Some(value));
        }
        return Ok(Some(Value::UNDEFINED));
    }
    Ok(Some(entry.value))
}

pub(super) type GetStep = Option<(Option<Value>, Option<ObjectId>)>;

pub(super) fn get_primitive_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    if let Some(id) = recv.as_string() {
        if atom_text_is(vm, atom, "length") {
            let length = vm.heap.strings.len(id);
            return Ok(Value::from_i32(length as i32));
        }
        if let Some(proto) = vm.intrinsics.string_proto {
            return get_property(vm, host, Value::from_object(proto), atom);
        }
        return Ok(Value::UNDEFINED);
    }
    if recv.is_number() {
        if let Some(proto) = vm.intrinsics.number_proto {
            return get_property(vm, host, Value::from_object(proto), atom);
        }
        return Ok(Value::UNDEFINED);
    }
    if recv.is_bool() {
        if let Some(proto) = vm.intrinsics.boolean_proto {
            return get_property(vm, host, Value::from_object(proto), atom);
        }
        return Ok(Value::UNDEFINED);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn get_on_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
) -> Result<GetStep, JsError> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let key = atom_key_value(vm, atom);
        let value = host.host_get_prop(vm, header.host_handle(), recv, atom)?;
        let _ = key;
        return Ok(Some((Some(value), None)));
    }
    if header.shape == ShapeId::PROXY {
        return Err(type_error("Proxy property access is not supported yet"));
    }
    if header.shape == ShapeId::DICT {
        if let Some(value) = get_dict_property(vm, host, header.aux, recv, atom)? {
            return Ok(Some((Some(value), None)));
        }
        return Ok(Some((None, header.proto)));
    }
    if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        let value = read_own_slot(vm, id, header, slot.offset);
        return Ok(Some((Some(value), None)));
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        let length = array_length(vm, id);
        return Ok(Some((Some(Value::from_number(f64::from(length))), None)));
    }
    if header.kind == ObjectKind::TypedArray
        && atom_text_is(vm, atom, "length")
        && let Some(view) = typed_view(vm, id)
        && view.kind != crate::realm::TYPED_DATA_VIEW
    {
        let length = view.length;
        return Ok(Some((Some(Value::from_number(f64::from(length))), None)));
    }
    Ok(Some((None, header.proto)))
}

pub(super) fn try_set_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return Ok(false);
        };
        let Some(entry) = dict.get(atom).copied() else {
            return Ok(false);
        };
        if entry.flags.is_accessor() {
            let setter = entry.setter;
            if is_callable(vm, setter) {
                vm.call_value(setter, recv, &[value], host)?;
            } else if strict {
                return Err(type_error("property has no setter"));
            }
            return Ok(true);
        }
        if !entry.flags.is_writable() {
            if strict {
                return Err(type_error("property is not writable"));
            }
            return Ok(false);
        }
        let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return Ok(false);
        };
        if let Some(entry) = dict.get_mut(atom) {
            entry.value = value;
            bump_proto_if_needed(vm, id);
        }
        return Ok(true);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(false);
    };
    if slot.flags.is_accessor() {
        return Ok(false);
    }
    if !slot.flags.is_writable() {
        if strict {
            return Err(type_error("property is not writable"));
        }
        return Ok(false);
    }
    write_own_slot(vm, id, slot.offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(true)
}

pub(super) fn set_on_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let mut current = vm.heap.header(id).proto;
    while let Some(proto) = current {
        let header = vm.heap.header(proto);
        if header.kind == ObjectKind::Host {
            return Ok(false);
        }
        if header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && let Some(entry) = dict.get(atom).copied()
            {
                return invoke_proto_setter(vm, host, entry, recv, value, strict);
            }
        } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
            if !slot.flags.is_writable() {
                if strict {
                    return Err(type_error("inherited property is not writable"));
                }
                return Ok(false);
            }
            return Ok(false);
        }
        current = header.proto;
    }
    Ok(false)
}

fn invoke_proto_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entry: crate::shape::DictEntry,
    recv: Value,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    if entry.flags.is_accessor() {
        if is_callable(vm, entry.setter) {
            vm.call_value(entry.setter, recv, &[value], host)?;
        } else if strict {
            return Err(type_error("property has no setter"));
        }
        return Ok(true);
    }
    if !entry.flags.is_writable() {
        if strict {
            return Err(type_error("inherited property is not writable"));
        }
        return Ok(false);
    }
    Ok(false)
}

/// Implements `[[Delete]]` for a string key.
pub fn delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    let Some(id) = value.as_object() else {
        return Ok(true);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let base = vm.enter_roots();
        let key = atom_key_value(vm, atom);
        vm.root_temp(key);
        let result = host.host_delete_prop(vm, header.host_handle(), key);
        vm.exit_roots(base);
        return result;
    }
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
            && let Some(entry) = dict.get(atom)
            && !entry.flags.contains(PropertyFlags::CONFIGURABLE)
        {
            return Ok(false);
        }
        if let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux) {
            dict.remove(atom);
        }
        bump_proto_if_needed(vm, id);
        return Ok(true);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(true);
    };
    if !slot.flags.contains(PropertyFlags::CONFIGURABLE) {
        return Ok(false);
    }
    let new_shape = vm.heap.shapes.delete_property(header.shape, atom);
    if new_shape == ShapeId::DICT {
        convert_to_dict(vm, id)?;
        let raw = vm.heap.header(id).aux;
        if let Some(dict) = vm.heap.dicts.get_raw_mut(raw) {
            dict.remove(atom);
        }
    } else {
        let mut next = header;
        next.shape = new_shape;
        vm.heap.set_header(id, &next);
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}

fn delete_dense_element(kind: &mut crate::heap::ElementsKind, index: u32) {
    match kind {
        crate::heap::ElementsKind::PackedI32(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = 0;
            }
        }
        crate::heap::ElementsKind::PackedF64(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = 0.0;
            }
        }
        crate::heap::ElementsKind::PackedValues(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = Value::EMPTY;
            }
        }
        crate::heap::ElementsKind::Sparse(map) => {
            map.remove(&index);
        }
        crate::heap::ElementsKind::Empty => {}
    }
}

/// Deletes an indexed element, returning the boolean delete result.
pub(crate) fn delete_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    let Some(index) = super::property::index_of_key(vm, key) else {
        let atom = super::ops::value_to_atom(vm, key)?;
        return delete_property(vm, host, target, atom);
    };
    let Some(id) = target.as_object() else {
        return Ok(true);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_delete_prop(vm, header.host_handle(), key);
    }
    if let Some(elements_id) = header.elements
        && let Some(kind) = vm.heap.elements.get_mut(elements_id)
    {
        delete_dense_element(kind, index);
    }
    Ok(true)
}

/// Enumerates own enumerable string keys in spec order (dense indices, then names).
pub fn own_enumerable_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<Vec<Value>, JsError> {
    let Some(id) = target.as_object() else {
        return Ok(Vec::new());
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_own_keys(vm, header.host_handle());
    }
    let mut keys: Vec<Value> = Vec::new();
    let element_length = array_length(vm, id);
    for index in 0..element_length {
        let Some(elements_id) = header.elements else {
            break;
        };
        if let Some(value) = vm.heap.elements.get_elem(elements_id, index)
            && !value.is_empty()
        {
            keys.push(Value::from_i32(index as i32));
        }
    }
    let props = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .map(|dict| {
                dict.iter()
                    .filter(|entry| entry.flags.contains(PropertyFlags::ENUMERABLE))
                    .map(|entry| entry.atom)
                    .collect::<Vec<Atom>>()
            })
            .unwrap_or_default()
    } else {
        shape_chain_props(vm, header.shape)
            .into_iter()
            .filter(|(_, _, flags)| flags.contains(PropertyFlags::ENUMERABLE))
            .map(|(atom, _, _)| atom)
            .collect()
    };
    for atom in props {
        if !atom.is_symbol() {
            keys.push(atom_key_value(vm, atom));
        }
    }
    Ok(keys)
}

/// Reads an own property descriptor as a `PropDesc` for internal callers.
pub fn get_own_property_desc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<Option<PropDesc>, JsError> {
    let Some(id) = target.as_object() else {
        return Ok(None);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let base = vm.enter_roots();
        vm.root_temp(key);
        let result = host.host_get_own_prop_desc(vm, header.host_handle(), key);
        vm.exit_roots(base);
        return result;
    }
    let atom = super::ops::value_to_atom(vm, key)?;
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
            && let Some(entry) = dict.get(atom)
        {
            let flags = entry.flags;
            if flags.is_accessor() {
                return Ok(Some(PropDesc::accessor(
                    entry.value,
                    entry.setter,
                    flags.contains(PropertyFlags::ENUMERABLE),
                    flags.contains(PropertyFlags::CONFIGURABLE),
                )));
            }
            return Ok(Some(PropDesc::data(
                entry.value,
                flags.is_writable(),
                flags.contains(PropertyFlags::ENUMERABLE),
                flags.contains(PropertyFlags::CONFIGURABLE),
            )));
        }
        return Ok(None);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(None);
    };
    let value = read_own_slot(vm, id, header, slot.offset);
    Ok(Some(PropDesc::data(
        value,
        slot.flags.is_writable(),
        slot.flags.contains(PropertyFlags::ENUMERABLE),
        slot.flags.contains(PropertyFlags::CONFIGURABLE),
    )))
}
