// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Object.keys`, `values`, `entries` and `assign`. A plain object is listed at once, and the
//! general path looks every key up again, because a getter or a proxy can change what follows.

use crate::builtins::number::box_primitive;
use crate::builtins::{Host, R, arg, make_array, make_array_owned, with_roots};
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::name_lists::{find_own_keys, insert_own_keys, own_shape_keys, plain_assign_count};
use crate::vm::property::read_own_slot;
use crate::vm::{Vm, array_from_values, atom_key_value, get_own_property_desc, new_array, plain_object};

use super::imp::{
    KeyKind, is_host_object, key_value, keys_of, nn, own_get, own_key_list, own_lookup, own_set,
};

#[cfg(test)]
mod fast_tests;

/// Copies the cached key array so callers can mutate their result without touching the cache,
/// avoiding per-key atom resolution and hash lookups on every hit.
pub(super) fn keys_fast(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    if let Some(id) = arg(args, 0).as_object()
        && let Some(list) = copy_cached_keys(vm, id)
    {
        return Ok(list);
    }
    collect_kinds(vm, host, args, 0)
}

#[inline]
fn copy_cached_keys(vm: &mut Vm, id: ObjectId) -> Option<Value> {
    if vm.global_object == Some(id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.elements.is_some() {
        return None;
    }
    if header.shape == ShapeId::EMPTY {
        return Some(new_array(vm, ElementsKind::Empty));
    }
    let (cached, elems) = find_own_keys(vm, header.shape)?;
    let ElementsKind::PackedValues(names) = vm.heap.elements.get(elems)? else {
        return None;
    };
    let copy = names.to_vec();
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(cached));
    let out = new_array(vm, ElementsKind::PackedValues(copy));
    vm.exit_roots(base);
    Some(out)
}

/// Lists the enumerable string keys (`mode` 0), their values (1) or pairs of both (2), as
/// `Object.keys`, `Object.values` and `Object.entries` do.
pub(super) fn collect_kinds(vm: &mut Vm, host: Host<'_>, args: &[Value], mode: u8) -> R<Value> {
    let target = nn(arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        if let Some(id) = target.as_object()
            && let Some(list) = collect_plain(vm, id, mode)?
        {
            return Ok(list);
        }
        let mut out = Vec::new();
        for key in keys_of(vm, host, target, false)? {
            if !is_enumerable(vm, host, target, key)? {
                continue;
            }
            let value = if mode == 0 {
                key_value(vm, key)
            } else {
                own_get(vm, host, target, key)?
            };
            vm.root_temp(value);
            if mode != 2 {
                out.push(value);
                continue;
            }
            let name = key_value(vm, key);
            vm.root_temp(name);
            let pair = make_array(vm, &[name, value])?;
            vm.root_temp(pair);
            out.push(pair);
        }
        make_array_owned(vm, out)
    })
}

/// Whether the property is still there and enumerable. A host object describes its own
/// properties, for which it needs the key as a value.
fn is_enumerable(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<bool> {
    if is_host_object(vm, target) {
        let key = key_value(vm, key);
        vm.root_temp(key);
        let desc = get_own_property_desc(vm, host, target, key)?;
        return Ok(desc.is_some_and(|desc| desc.enumerable == Some(true)));
    }
    let entry = own_lookup(vm, host, target, key)?;
    Ok(entry.is_some_and(|entry| entry.flags.contains(PropertyFlags::ENUMERABLE)))
}

/// Lists a plain object at once, unless a getter could change it in between.
/// Its keys are strings that all objects share.
fn collect_plain(vm: &mut Vm, id: ObjectId, mode: u8) -> R<Option<Value>> {
    if let Some(list) = collect_shaped(vm, id, mode)? {
        return Ok(Some(list));
    }
    let Some(properties) = plain_object::enumerable_properties(vm, id) else {
        return Ok(None);
    };
    if mode != 0
        && properties
            .iter()
            .any(|property| property.flags.is_accessor())
    {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(properties.len());
    for property in properties {
        if mode == 1 {
            out.push(property.value);
            continue;
        }
        let key = atom_key_value(vm, property.name);
        if mode == 0 {
            out.push(key);
            continue;
        }
        let pair = array_from_values(vm, &[key, property.value]);
        vm.root_temp(pair);
        out.push(pair);
    }
    make_array_owned(vm, out).map(Some)
}

fn collect_shaped(vm: &mut Vm, id: ObjectId, mode: u8) -> R<Option<Value>> {
    if vm.global_object == Some(id) {
        return Ok(None);
    }
    let header = vm.heap.header(id);
    let has_elements = header
        .elements
        .and_then(|raw| vm.heap.elements.get(raw))
        .is_some_and(|elements| !elements.is_empty());
    if header.kind != ObjectKind::Ordinary || has_elements {
        return Ok(None);
    }
    if header.shape == ShapeId::EMPTY {
        return Ok(Some(new_array(vm, ElementsKind::Empty)));
    }
    let Some(keys) = own_shape_keys(vm, header.shape) else {
        return Ok(None);
    };
    if keys.is_empty() {
        return Ok(Some(new_array(vm, ElementsKind::Empty)));
    }
    if mode == 1 {
        let mut out = Vec::with_capacity(keys.len());
        for key in keys.iter() {
            out.push(read_own_slot(vm, id, header, key.offset));
        }
        return make_array_owned(vm, out).map(Some);
    }
    if mode == 0 {
        let mut out = Vec::with_capacity(keys.len());
        for key in keys.iter() {
            let name = atom_key_value(vm, key.atom);
            if name.as_string().is_some_and(StringId::is_gc_managed) {
                vm.root_temp(name);
            }
            out.push(name);
        }
        let copy = out.clone();
        let result = new_array(vm, ElementsKind::PackedValues(out));
        vm.root_temp(result);
        let cached = new_array(vm, ElementsKind::PackedValues(copy));
        if let Some(list_id) = cached.as_object()
            && let Some(elements) = vm.heap.elements_of(list_id)
        {
            insert_own_keys(vm, header.shape, list_id, elements);
        }
        return Ok(Some(result));
    }
    let mut out = Vec::with_capacity(keys.len());
    for key in keys.iter() {
        let name = atom_key_value(vm, key.atom);
        if name.as_string().is_some_and(StringId::is_gc_managed) {
            vm.root_temp(name);
        }
        let value = read_own_slot(vm, id, header, key.offset);
        let pair = new_array(vm, ElementsKind::PackedValues(vec![name, value]));
        vm.root_temp(pair);
        out.push(pair);
    }
    Ok(Some(new_array(vm, ElementsKind::PackedValues(out))))
}

pub(super) fn assign(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let target = if target.is_object() {
        target
    } else {
        box_primitive(vm, host, target)?
    };
    if args.len() == 2
        && let (Some(dest), Some(from)) = (target.as_object(), args[1].as_object())
        && assign_empty_plain(vm, dest, from)
    {
        return Ok(target);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        for &source in args.iter().skip(1) {
            if source.is_nullish() {
                continue;
            }
            vm.root_temp(source);
            if assign_plain(vm, host, target, source)? {
                continue;
            }
            let keys = own_key_list(vm, host, source)?;
            for &key in &keys {
                if let KeyKind::Atom(atom) = key {
                    vm.root_atom(atom);
                }
            }
            for key in keys {
                assign_key(vm, host, target, source, key)?;
            }
        }
        Ok(target)
    })
}

/// Copies the properties of a plain object. After the first one that calls something, the
/// source may have changed, so all others are looked up again.
fn assign_plain(vm: &mut Vm, host: Host<'_>, target: Value, source: Value) -> R<bool> {
    let (Some(id), Some(from)) = (target.as_object(), source.as_object()) else {
        return Ok(false);
    };
    if assign_empty_plain(vm, id, from) {
        return Ok(true);
    }
    let Some(properties) = plain_object::own_properties(vm, from) else {
        return Ok(false);
    };
    let mut called = false;
    for index in 0..properties.len() {
        let property = properties[index];
        if !called && !property.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        if !called {
            let calls = property.flags.is_accessor()
                || !plain_object::assign(vm, id, property.name, property.value);
            if calls {
                for rest in properties.iter().skip(index) {
                    vm.root_atom(rest.name);
                }
            }
            called = calls;
        }
        if called {
            let key = KeyKind::Atom(property.name);
            assign_key(vm, host, target, source, key)?;
        }
    }
    Ok(true)
}

/// Copies all own slots and the shape of `source` onto an empty ordinary `dest`.
/// Returns false when prototypes, flags or keys require property-by-property assignment.
fn assign_empty_plain(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    if vm.global_object == Some(dest) || vm.global_object == Some(source) {
        return false;
    }
    let src = vm.heap.header(source);
    let dst = vm.heap.header(dest);
    if src.kind != ObjectKind::Ordinary
        || src.elements.is_some()
        || dst.kind != ObjectKind::Ordinary
        || dst.flags != FLAG_EXTENSIBLE
        || dst.elements.is_some()
        || dst.shape != ShapeId::EMPTY
        || dst.aux != 0
    {
        return false;
    }
    if src.shape == ShapeId::EMPTY {
        return true;
    }
    let Some(count) = plain_assign_count(vm, src.shape, dst.proto) else {
        return false;
    };
    let inline = count.min(u16::from(dst.inline_cap));
    if inline < count
        && vm
            .heap
            .reserve_outside(dest, usize::from(count - inline))
            .is_none()
    {
        return false;
    }
    for offset in 0..inline {
        let value = read_own_slot(vm, source, src, offset);
        vm.heap.set_inline_value(dest, offset as u8, value);
    }
    for offset in inline..count {
        let value = read_own_slot(vm, source, src, offset);
        let index = u32::from(offset - inline);
        vm.heap.set_outside_value(dest, index, value);
    }
    vm.heap.set_shape(dest, src.shape);
    true
}

fn assign_key(vm: &mut Vm, host: Host<'_>, target: Value, source: Value, key: KeyKind) -> R<()> {
    if is_enumerable(vm, host, source, key)? {
        let value = own_get(vm, host, source, key)?;
        vm.root_temp(value);
        own_set(vm, host, target, key, value)?;
    }
    Ok(())
}
