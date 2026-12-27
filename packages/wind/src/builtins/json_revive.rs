// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast reviver walk: plain-object slots and dense array elements are read and
//! written directly, so the generic property path only runs for exotic objects.

use crate::builtins::json_codec::JsonSources;
use super::{
    R, create_json_property, delete_json_property, format_u64, internalize, internalize_known, sval,
};
use crate::atom::Atom;
use crate::heap::{
    FLAG_CALLABLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, FLAG_SHARED_ELEMENTS, ObjHeader,
    ObjectKind,
};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::ShapeId;
use crate::value::{ObjectId, Value};
use crate::vm::name_lists::{ShapeKey, own_shape_keys};
use crate::vm::property::{atom_key_value, write_own_slot};
use crate::vm::Vm;

/// Walks `value`'s children through the reviver without host property hooks.
/// Returns false when the object needs the generic path.
pub(super) fn walk_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<bool> {
    let Some(id) = value.as_object() else {
        return Ok(false);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        return walk_array(vm, host, value, id, reviver, sources, needs_context).map(|()| true);
    }
    if !is_walkable_plain(&header) {
        return Ok(false);
    }
    let Some(keys) = own_shape_keys(vm, header.shape) else {
        return Ok(false);
    };
    walk_plain_object(vm, host, value, id, &keys, reviver, sources, needs_context).map(|()| true)
}

fn is_walkable_plain(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Ordinary
        && header.aux_u32 == 0
        && (header.flags & FLAG_CALLABLE) == 0
        && header.shape != ShapeId::DICT
        && header.shape != ShapeId::PROXY
        && header.elements.is_none()
}

#[allow(clippy::too_many_arguments)]
fn walk_plain_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    keys: &[ShapeKey],
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<()> {
    for key in keys {
        let roots = vm.heap.roots.len();
        let name = atom_key_value(vm, key.atom);
        vm.root_temp(name);
        let (current, default_slot) = match read_slot(vm, id, key.atom, key.offset) {
            Some((slot_value, default_slot)) => (Some(slot_value), default_slot),
            None => (None, None),
        };
        if let Some(current) = current {
            vm.root_temp(current);
        }
        let updated = match current {
            Some(current) => internalize_known(
                vm,
                host,
                value,
                name,
                current,
                reviver,
                sources,
                needs_context,
            )?,
            None => internalize(vm, host, value, name, reviver, sources, needs_context)?,
        };
        vm.root_temp(updated);
        write_back(vm, host, value, id, default_slot, name, updated)?;
        vm.heap.roots.truncate(roots);
    }
    Ok(())
}

/// Reads an own data slot when the shape still maps `atom` to `offset`.
/// Also returns `(shape, offset)` when the slot has default data flags for direct write-back.
fn read_slot(
    vm: &Vm,
    id: ObjectId,
    atom: Atom,
    offset: u16,
) -> Option<(Value, Option<(ShapeId, u16)>)> {
    let header = vm.heap.header(id);
    if header.elements.is_some() || header.shape == ShapeId::DICT {
        return None;
    }
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.offset != offset || slot.flags.is_accessor() {
        return None;
    }
    let default_slot = (slot.flags == PropertyFlags::DEFAULT
        && header.kind == ObjectKind::Ordinary
        && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO) == 0
        && vm.global_object != Some(id))
    .then_some((header.shape, offset));
    Some((
        crate::builtins::json_codec::read_plain_property_fast(&vm.heap, id, &header, offset),
        default_slot,
    ))
}

fn write_back(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    id: ObjectId,
    default_slot: Option<(ShapeId, u16)>,
    name: Value,
    updated: Value,
) -> R<()> {
    if updated.is_undefined() {
        return delete_json_property(vm, host, holder, name);
    }
    if let Some((shape, offset)) = default_slot {
        let header = vm.heap.header(id);
        if header.shape == shape
            && header.elements.is_none()
            && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO) == 0
            && write_own_slot(vm, id, offset, updated).is_ok()
        {
            return Ok(());
        }
    }
    create_json_property(vm, host, holder, name, updated)
}

fn walk_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<()> {
    let Some(elements) = vm.heap.header(id).elements else {
        return Ok(());
    };
    let length = match vm.heap.elements.get(elements) {
        Some(kind) => kind.len(),
        None => return Ok(()),
    };
    for index in 0..length {
        let roots = vm.heap.roots.len();
        let mut buf = [0u8; 20];
        let name = sval(vm, format_u64(index as u64, &mut buf));
        vm.root_temp(name);
        let current = read_element(vm, id, index);
        if let Some(current) = current {
            vm.root_temp(current);
        }
        let updated = match current {
            Some(current) => internalize_known(
                vm,
                host,
                value,
                name,
                current,
                reviver,
                sources,
                needs_context,
            )?,
            None => internalize(vm, host, value, name, reviver, sources, needs_context)?,
        };
        vm.root_temp(updated);
        write_element(vm, host, value, id, index, name, updated)?;
        vm.heap.roots.truncate(roots);
    }
    Ok(())
}

fn read_element(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    let elements = vm.heap.header(id).elements?;
    let kind = vm.heap.elements.get(elements)?;
    match kind.get(index) {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

fn write_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    id: ObjectId,
    index: u32,
    name: Value,
    updated: Value,
) -> R<()> {
    if updated.is_undefined() {
        return delete_json_property(vm, host, holder, name);
    }
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DENSE_ARRAY
        && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS) == 0
        && let Some(elements) = header.elements
        && vm
            .heap
            .elements
            .overwrite(elements, index, updated)
            .is_some()
    {
        return Ok(());
    }
    create_json_property(vm, host, holder, name, updated)
}
