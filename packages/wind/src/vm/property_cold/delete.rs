// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold property and element deletion (`[[Delete]]`) for shaped, dictionary, dense, host,
//! and proxy objects.

use crate::atom::Atom;
use crate::builtins::proxy;
use crate::error::JsError;
use crate::heap::{ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use super::super::Vm;
use super::super::property_errors;
use super::super::property::{
    atom_key_value, bump_proto_if_needed, canonical_numeric_index, is_integer_indexed, type_error,
    typed_numeric_index_valid, write_own_slot,
};
use super::{atom_index, convert_to_dict, element_flags, is_proxy_object, own_descriptor_atom};

fn current_frame_strict(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::super::frame::FRAME_IS_STRICT))
}
fn delete_dense_element(kind: &mut crate::heap::ElementsKind, index: u32) {
    if matches!(kind, crate::heap::ElementsKind::Sparse(_)) {
        if let crate::heap::ElementsKind::Sparse(map) = kind {
            map.remove(&index);
        }
        return;
    }
    if matches!(kind, crate::heap::ElementsKind::Empty) {
        return;
    }
    kind.promote_to_values();
    if let crate::heap::ElementsKind::PackedValues(values) = kind
        && let Some(slot) = values.get_mut(index as usize)
    {
        *slot = Value::EMPTY;
    }
}
pub(crate) fn remove_dense_element(vm: &mut Vm, id: ObjectId, index: u32) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    let Some(elements_id) = header.elements else {
        return Ok(true);
    };
    let present = vm
        .heap
        .elements
        .get_elem(elements_id, index)
        .is_some_and(|value| !value.is_empty());
    if !present {
        return Ok(true);
    }
    if !element_flags(header).contains(PropertyFlags::CONFIGURABLE) {
        return Ok(false);
    }
    if let Some(elements_id) = vm.heap.own_elements(id)
        && let Some(mut kind) = vm.heap.elements.get_mut(elements_id)
    {
        delete_dense_element(&mut kind, index);
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}
fn named_own_configurable(vm: &Vm, header: ObjHeader, atom: Atom) -> Option<bool> {
    if header.shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = dict.get(atom)?;
        Some(entry.flags.contains(PropertyFlags::CONFIGURABLE))
    } else {
        let slot = vm.heap.shapes.lookup(header.shape, atom)?;
        Some(slot.flags.contains(PropertyFlags::CONFIGURABLE))
    }
}
fn delete_own_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Result<bool, JsError> {
    let header = super::super::observe_closure_meta(vm, id, vm.heap.header(id), atom)?;
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return Ok(false);
    }
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        return Ok(!typed_numeric_index_valid(vm, host, id, index));
    }
    if header.kind == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && let Some((flags, _)) = super::super::arguments::mapped_props(vm, id, index)
    {
        if !flags.contains(PropertyFlags::CONFIGURABLE) {
            return Ok(false);
        }
        super::super::arguments::clear_mapping(vm, id, index);
    }
    let Some(desc) = own_descriptor_atom(vm, host, id, atom)? else {
        return Ok(true);
    };
    if !desc.configurable.unwrap_or(false) {
        return Ok(false);
    }
    let header = vm.heap.header(id);
    if let Some(index) = atom_index(vm, atom)
        && header.kind != ObjectKind::TypedArray
        && !remove_dense_element(vm, id, index)?
    {
        return Ok(false);
    }
    let header = vm.heap.header(id);
    if named_own_configurable(vm, header, atom).is_none() {
        return Ok(true);
    }
    if header.shape == ShapeId::DICT {
        let removed = vm
            .heap
            .dicts
            .get_raw_mut(header.aux)
            .and_then(|mut dict| dict.remove(atom));
        if removed.is_some_and(|old| old.flags.is_accessor()) {
            vm.heap.shapes.bump_own_accessor_epoch();
        }
    } else {
        let new_shape = vm.heap.shapes.delete_property(header.shape, atom);
        if new_shape == ShapeId::DICT {
            convert_to_dict(vm, id)?;
            let raw = vm.heap.header(id).aux;
            let removed = vm
                .heap
                .dicts
                .get_raw_mut(raw)
                .and_then(|mut d| d.remove(atom));
            if removed.is_some_and(|old| old.flags.is_accessor()) {
                vm.heap.shapes.bump_own_accessor_epoch();
            }
        } else {
            // The place stays, and the collector reads all places. Without this the value would
            // live for as long as the object does.
            if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
                if slot.flags.is_accessor() {
                    vm.heap.shapes.bump_own_accessor_epoch();
                }
                write_own_slot(vm, id, slot.offset, Value::UNDEFINED)?;
            }
            vm.heap.set_shape(id, new_shape);
        }
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}
pub(crate) fn delete_property_raw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    if value.is_nullish() {
        return Err(type_error("Cannot convert undefined or null to object"));
    }
    if let Some(text) = value.as_string() {
        let index = atom_index(vm, atom);
        let present = index.is_some_and(|i| i < vm.heap.strings.len(text));
        return Ok(!present && atom != Atom::LENGTH);
    }
    let Some(id) = value.as_object() else {
        return Ok(true);
    };
    if vm.global_object == Some(id)
        && let Some(deleted) = super::super::delete_on_window(vm, host, id, atom)?
    {
        return Ok(deleted);
    }
    if let Some(deleted) = super::super::plain_object::delete(vm, id, atom, false) {
        return Ok(deleted);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let base = vm.enter_roots();
        let key = atom_key_value(vm, atom);
        vm.root_temp(key);
        let result = host.host_delete_prop(vm, header.host_handle(), key);
        vm.exit_roots(base);
        return result;
    }
    if is_proxy_object(header) {
        return proxy::proxy_delete_property(vm, host, id, atom);
    }
    delete_own_key(vm, host, id, atom)
}
fn is_global_or_window(vm: &Vm, target: Value) -> Option<ObjectId> {
    let global = vm.global_object?;
    let id = target.as_object()?;
    (id == global || vm.heap.header(global).proto == Some(id)).then_some(global)
}
/// Implements `[[Delete]]` for a string key, throwing in strict mode on failure.
pub fn delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    let result = delete_property_raw(vm, host, value, atom)?;
    if !result && current_frame_strict(vm) {
        return Err(property_errors::not_deletable(vm, value, atom));
    }
    if result && let Some(global) = is_global_or_window(vm, value) {
        super::super::sync_global_definition(vm, global, atom);
    }
    Ok(result)
}
/// Deletes an indexed element, returning the boolean delete result.
pub(crate) fn delete_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    if super::super::keyed::delete(vm, target, key) {
        return Ok(true);
    }
    // The error needs the key as well, and a page must not see its conversion twice.
    let key = if key.is_object() && !target.is_nullish() {
        let atom = super::super::ops::value_to_atom(vm, host, key)?;
        super::super::property::atom_key_value(vm, atom)
    } else {
        key
    };
    let result = delete_index_raw(vm, host, target, key)?;
    if !result && current_frame_strict(vm) {
        let atom = super::super::ops::value_to_atom(vm, host, key)?;
        return Err(property_errors::not_deletable(vm, target, atom));
    }
    if result && let Some(global) = is_global_or_window(vm, target) {
        let atom = super::super::ops::value_to_atom(vm, host, key)?;
        super::super::sync_global_definition(vm, global, atom);
    }
    Ok(result)
}
fn delete_index_raw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    if target.is_nullish() {
        return Err(type_error("Cannot convert undefined or null to object"));
    }
    let index = super::super::property::index_of_key(vm, key);
    let (Some(id), Some(index)) = (target.as_object(), index) else {
        let atom = super::super::ops::value_to_atom(vm, host, key)?;
        return delete_property_raw(vm, host, target, atom);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_delete_prop(vm, header.host_handle(), key);
    }
    let atom = vm.atoms.intern_u32(index);
    delete_property_raw(vm, host, target, atom)
}
