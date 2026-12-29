// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast reviver walk: plain-object slots and dense array elements are read and
//! written directly, so the generic property path only runs for exotic objects.

use super::{
    R, create_json_property, delete_json_property, err, format_u64, holder_get, length_of,
    ordered_object_keys, plain_object, sval,
};
use crate::builtins::array::is_array_value;
use crate::builtins::json_codec::{JsonSources, read_plain_property_fast};
use crate::builtins::object::define_data;
use crate::error::ErrorKind;
use crate::heap::{
    FLAG_CALLABLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, FLAG_SHARED_ELEMENTS, ObjHeader,
    ObjectKind, SlabClass,
};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::name_lists::{ShapeKey, own_shape_keys};
use crate::vm::property::{atom_key_value, write_own_slot};
use crate::vm::{Callback, NativeCallGuard, Vm, with_callback_dyn};

/// Walks the freshly parsed root under one callback guard so member invocations reuse the
/// stack, root, and active-frame guards instead of re-entering them per property.
pub(super) fn revive_root(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    empty: Value,
    parsed: Value,
    reviver: Value,
    sources: Option<&JsonSources>,
) -> R<Value> {
    let mut result = Value::UNDEFINED;
    with_callback_dyn(
        vm,
        host,
        reviver,
        Value::UNDEFINED,
        &mut |vm, host, callback| {
            result = if parsed.is_object() {
                internalize_object(vm, host, holder, empty, parsed, callback, sources)?
            } else {
                call_reviver(vm, host, holder, empty, parsed, callback, sources)?
            };
            Ok(())
        },
    )?;
    Ok(result)
}

// A reviver can create cycles in the holder graph, so every recursive object walk
// checks the native stack guard to stop before overflowing the Wasm stack.
#[cold]
#[inline(never)]
#[optimize(size)]
fn internalize(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<Value> {
    let Some(guard) = NativeCallGuard::enter_weighted(vm, 0) else {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    };
    let vm = &mut *guard.vm;
    let roots = vm.heap.roots.len();
    let value = holder_get(vm, host, holder, name)?;
    vm.root_temp(value);
    let result = if value.is_object() {
        internalize_object_body(vm, host, holder, name, value, reviver, sources)
    } else {
        call_reviver(vm, host, holder, name, value, reviver, sources)
    };
    vm.heap.roots.truncate(roots);
    result
}

fn internalize_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<Value> {
    let Some(guard) = NativeCallGuard::enter_weighted(vm, 0) else {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    };
    let vm = &mut *guard.vm;
    internalize_object_body(vm, host, holder, name, value, reviver, sources)
}

fn internalize_object_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<Value> {
    if !walk_children(vm, host, value, reviver, sources)? {
        walk_children_generic(vm, host, value, reviver, sources)?;
    }
    call_reviver(vm, host, holder, name, value, reviver, sources)
}

#[inline(always)]
fn call_reviver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<Value> {
    let Some(sources) = sources else {
        return reviver.call_two_with_this(vm, host, holder, name, value);
    };
    call_reviver_with_context(vm, host, holder, name, value, reviver, sources)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn call_reviver_with_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: &Callback,
    sources: &JsonSources,
) -> R<Value> {
    let roots = vm.heap.roots.len();
    let context_id = plain_object(vm, SlabClass::Class1, vm.intrinsics.object_proto);
    let context = Value::from_object(context_id);
    vm.root_temp(context);
    if let Some(source) = source_for(vm, holder, name, value, sources) {
        let source_value = Value::from_string(vm.heap.strings.intern_name(source));
        vm.root_temp(source_value);
        let atom = vm.atoms.intern("source");
        let _ = define_data(vm, context_id, atom, source_value, PropertyFlags::DEFAULT)?;
    }
    let result = reviver.call_with_this(vm, host, holder, &[name, value, context]);
    vm.heap.roots.truncate(roots);
    result
}

#[optimize(size)]
fn source_for<'a>(
    vm: &Vm,
    holder: Value,
    name: Value,
    value: Value,
    sources: &'a JsonSources,
) -> Option<&'a str> {
    let holder_id = holder.as_object()?;
    let sid = name.as_string()?;
    let atom = match vm.heap.strings.key_atom(sid) {
        Some(atom) => atom,
        None => {
            let key = vm.heap.strings.name_text(sid);
            vm.atoms.lookup(&key)?
        }
    };
    let entry = sources.find(holder_id, atom)?;
    crate::builtins::proxy::same_value(vm, entry.value, value).then(|| sources.source_text(entry))
}

fn walk_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<bool> {
    let Some(id) = value.as_object() else {
        return Ok(false);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        return walk_array(vm, host, id, reviver, sources).map(|()| true);
    }
    if !is_walkable_plain(&header) {
        return Ok(false);
    }
    let Some(keys) = own_shape_keys(vm, header.shape) else {
        return Ok(false);
    };
    walk_plain_object(vm, host, id, header.shape, &keys, reviver, sources).map(|()| true)
}

fn is_walkable_plain(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Ordinary
        && header.aux_u32 == 0
        && (header.flags & FLAG_CALLABLE) == 0
        && header.shape != ShapeId::DICT
        && header.shape != ShapeId::PROXY
        && header.elements.is_none()
}

fn walk_plain_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    initial_shape: ShapeId,
    keys: &[ShapeKey],
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let holder = Value::from_object(id);
    let not_global = vm.global_object != Some(id);
    let roots = vm.heap.roots.len();
    vm.root_temp(Value::UNDEFINED);
    vm.root_temp(Value::UNDEFINED);
    let loop_roots = vm.heap.roots.len();
    for &key in keys {
        let name = atom_key_value(vm, key.atom);
        vm.heap.roots.set(roots, name);
        let (current, default_slot) = read_slot(vm, id, initial_shape, not_global, key);
        let updated = match current {
            Some(current) if !current.is_object() => {
                vm.heap.roots.set(roots + 1, current);
                call_reviver(vm, host, holder, name, current, reviver, sources)?
            }
            Some(current) => {
                vm.heap.roots.set(roots + 1, current);
                internalize_object(vm, host, holder, name, current, reviver, sources)?
            }
            None => {
                vm.heap.roots.set(roots + 1, Value::UNDEFINED);
                internalize(vm, host, holder, name, reviver, sources)?
            }
        };
        vm.heap.roots.set(roots + 1, updated);
        write_back(vm, host, holder, id, default_slot, name, updated)?;
        if vm.heap.roots.len() != loop_roots {
            vm.heap.roots.truncate(loop_roots);
        }
    }
    vm.heap.roots.truncate(roots);
    Ok(())
}

// Dynamic shapes are immutable, so matching `initial_shape` guarantees `key`'s offset,
// data kind, and flags without repeating `ShapeTable::lookup` on every member.
#[inline(always)]
fn read_slot(
    vm: &Vm,
    id: ObjectId,
    initial_shape: ShapeId,
    not_global: bool,
    key: ShapeKey,
) -> (Option<Value>, Option<(ShapeId, u16)>) {
    let header = vm.heap.header(id);
    if header.shape == initial_shape && header.elements.is_none() {
        let default_slot = (key.flags == PropertyFlags::DEFAULT
            && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO) == 0
            && not_global)
            .then_some((initial_shape, key.offset));
        let value = read_plain_property_fast(&vm.heap, id, &header, key.offset);
        return (Some(value), default_slot);
    }
    read_slot_slow(vm, id, header, not_global, key)
}

#[cold]
#[inline(never)]
fn read_slot_slow(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    not_global: bool,
    key: ShapeKey,
) -> (Option<Value>, Option<(ShapeId, u16)>) {
    if header.elements.is_some() || header.shape == ShapeId::DICT {
        return (None, None);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, key.atom) else {
        return (None, None);
    };
    if slot.offset != key.offset || slot.flags.is_accessor() {
        return (None, None);
    }
    let default_slot = (slot.flags == PropertyFlags::DEFAULT
        && header.kind == ObjectKind::Ordinary
        && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO) == 0
        && not_global)
        .then_some((header.shape, key.offset));
    let value = read_plain_property_fast(&vm.heap, id, &header, key.offset);
    (Some(value), default_slot)
}

#[inline(always)]
fn write_back(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    id: ObjectId,
    default_slot: Option<(ShapeId, u16)>,
    name: Value,
    updated: Value,
) -> R<()> {
    let Some((shape, offset)) = default_slot.filter(|_| !updated.is_undefined()) else {
        return write_back_slow(vm, host, holder, name, updated);
    };
    let header = vm.heap.header(id);
    if header.shape != shape
        || header.elements.is_some()
        || header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO) != 0
    {
        return write_back_slow(vm, host, holder, name, updated);
    }
    if offset < u16::from(header.inline_cap) {
        let slot = offset as u8;
        if vm.heap.inline_value(id, slot).to_bits() != updated.to_bits() {
            vm.heap.set_inline_value(id, slot, updated);
        }
        return Ok(());
    }
    let outside = u32::from(offset) - u32::from(header.inline_cap);
    if vm
        .heap
        .outside_value(id, outside)
        .is_some_and(|existing| existing.to_bits() == updated.to_bits())
    {
        return Ok(());
    }
    if write_own_slot(vm, id, offset, updated).is_ok() {
        return Ok(());
    }
    write_back_slow(vm, host, holder, name, updated)
}

#[cold]
#[inline(never)]
fn write_back_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    updated: Value,
) -> R<()> {
    if updated.is_undefined() {
        return delete_json_property(vm, host, holder, name);
    }
    create_json_property(vm, host, holder, name, updated)
}

fn walk_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<()> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let _ = vm.heap.own_elements(id);
    }
    let Some(elements) = vm.heap.header(id).elements else {
        return Ok(());
    };
    let length = match vm.heap.elements.get(elements) {
        Some(kind) => kind.len(),
        None => return Ok(()),
    };
    if length == 0 {
        return Ok(());
    }
    let holder = Value::from_object(id);
    let roots = vm.heap.roots.len();
    vm.root_temp(Value::UNDEFINED);
    vm.root_temp(Value::UNDEFINED);
    let loop_roots = vm.heap.roots.len();
    for index in 0..length {
        let name = index_key(vm, index);
        vm.heap.roots.set(roots, name);
        let current = read_element(vm, id, index);
        let updated = match current {
            Some(current) if !current.is_object() => {
                vm.heap.roots.set(roots + 1, current);
                call_reviver(vm, host, holder, name, current, reviver, sources)?
            }
            Some(current) => {
                vm.heap.roots.set(roots + 1, current);
                internalize_object(vm, host, holder, name, current, reviver, sources)?
            }
            None => {
                vm.heap.roots.set(roots + 1, Value::UNDEFINED);
                internalize(vm, host, holder, name, reviver, sources)?
            }
        };
        vm.heap.roots.set(roots + 1, updated);
        write_element(vm, host, holder, id, index, name, updated)?;
        if vm.heap.roots.len() != loop_roots {
            vm.heap.roots.truncate(loop_roots);
        }
    }
    vm.heap.roots.truncate(roots);
    Ok(())
}

#[inline(always)]
fn index_key(vm: &mut Vm, index: u32) -> Value {
    if index < 10 {
        return Value::from_string(StringId(u32::from(b'0') + 1 + index));
    }
    index_key_slow(vm, index)
}

#[cold]
#[inline(never)]
fn index_key_slow(vm: &mut Vm, index: u32) -> Value {
    let mut buf = [0u8; 20];
    sval(vm, format_u64(u64::from(index), &mut buf))
}

#[inline(always)]
fn read_element(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    let header = vm.heap.header(id);
    vm.heap.array_elem_get(id, &header, index)
}

#[inline(always)]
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
        return write_back_slow(vm, host, holder, name, updated);
    }
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DENSE_ARRAY
        && header.flags & (FLAG_FROZEN | FLAG_SEALED | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS) == 0
        && let Some(elements) = header.elements
    {
        if let Some(kind) = vm.heap.elements.get(elements)
            && let Some(existing) = kind.get(index)
            && !existing.is_empty()
            && existing.to_bits() == updated.to_bits()
        {
            return Ok(());
        }
        if vm
            .heap
            .elements
            .overwrite(elements, index, updated)
            .is_some()
        {
            return Ok(());
        }
    }
    write_back_slow(vm, host, holder, name, updated)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn walk_children_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    reviver: &Callback,
    sources: Option<&JsonSources>,
) -> R<()> {
    if is_array_value(vm, host, value)? {
        let length = length_of(vm, host, value)?;
        let mut index = 0u64;
        while index < length {
            let roots = vm.heap.roots.len();
            let mut buf = [0u8; 20];
            let key = sval(vm, format_u64(index, &mut buf));
            vm.root_temp(key);
            let updated = internalize(vm, host, value, key, reviver, sources)?;
            vm.root_temp(updated);
            write_back_slow(vm, host, value, key, updated)?;
            vm.heap.roots.truncate(roots);
            index += 1;
        }
        return Ok(());
    }
    let keys_roots = vm.heap.roots.len();
    let keys = ordered_object_keys(vm, host, value)?;
    for &key in &keys {
        vm.root_temp(key);
    }
    for key in keys {
        let roots = vm.heap.roots.len();
        let updated = internalize(vm, host, value, key, reviver, sources)?;
        vm.root_temp(updated);
        write_back_slow(vm, host, value, key, updated)?;
        vm.heap.roots.truncate(roots);
    }
    vm.heap.roots.truncate(keys_roots);
    Ok(())
}
