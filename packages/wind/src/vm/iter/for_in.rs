// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops over the enumerable names of an object and its prototypes.

use super::*;
use crate::builtins::object::own_entry;
use crate::shape::PropertyFlags;
use crate::vm::plain_object::{enumerable_properties, visit_plain};

/// Starts a for-in enumerator over own and inherited enumerable keys.
#[rustfmt::skip]
pub(crate) fn for_in_start(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value, _instr_pc: u32) -> Result<Value, JsError> {
    let boxed = !source.is_object() && !source.is_nullish();
    let source = if boxed { crate::builtins::number::box_primitive(vm, host, source)? } else { source };
    let base = vm.enter_roots(); vm.root_temp(source);
    if let Some(keys) = plain_keys(vm, source) { let state = array_from_values(vm, &keys); vm.exit_roots(base); return Ok(state); }
    let outcome = (|| -> Result<Value, JsError> {
        let (mut keys, mut seen): (Vec<Value>, std::collections::HashSet<Atom>) = (Vec::new(), Default::default()); let mut current = source;
        for _ in 0..256 {
            let own_keys = match current.as_object() { Some(id) if vm.heap.header(id).kind == ObjectKind::Host => { let handle = vm.heap.header(id).host_handle(); host.host_own_keys(vm, handle)? }, Some(_) => crate::vm::own_property_keys(vm, host, current)?, None => Vec::new() }; for &key in &own_keys { vm.root_temp(key); }
            for &key in &own_keys { if !key.is_string() { continue; } let Some(id) = key.as_string() else { continue }; let text = vm.heap.strings.to_rust_string_lossy(id); let atom = vm.atoms.intern(&text);
                if !seen.insert(atom) { continue; }
                if let Some(desc) = property_cold::get_own_property_desc(vm, host, current, key)? && desc.enumerable == Some(true) { keys.push(key); }
            }
            let Some(id) = current.as_object() else { break }; let header = vm.heap.header(id);
            let next = if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY { crate::builtins::proxy::proxy_get_prototype_of(vm, host, id)? } else if header.kind == ObjectKind::Host { host.host_get_proto(vm, header.host_handle())? } else { header.proto };
            let Some(next) = next else { break }; current = Value::from_object(next); vm.root_temp(current);
        }
        keys.splice(0..0, [source, Value::from_i32(FOR_IN_KEYS as i32), NO_SHAPE]);
        Ok(array_from_values(vm, &keys))
    })();
    vm.exit_roots(base); outcome
}

// A for-in loop keeps the object, the position of the next key, a shape and the keys in one
// array that only its register refers to. However the loop is left, nothing has to release it.
const FOR_IN_CURSOR: u32 = 1;
const FOR_IN_SHAPE: u32 = 2;
const FOR_IN_KEYS: u32 = 3;
/// Marks a loop that has to look every key up again. No object has this shape.
const NO_SHAPE: Value = Value::from_i32(-1);

/// Lists the state of a loop over a plain object whose prototypes are plain, too.
fn plain_keys(vm: &mut Vm, source: Value) -> Option<Vec<Value>> {
    let id = source.as_object()?;
    let own = enumerable_properties(vm, id)?;
    let mut names: Vec<Atom> = own.iter().map(|property| property.name).collect();
    let header = vm.heap.header(id);
    // While the object keeps its shape, it also keeps all of its own names. A dictionary can
    // lose one without that, and so can a prototype.
    let mut shape = NO_SHAPE;
    if header.shape != ShapeId::DICT {
        shape = Value::from_i32(header.shape.0 as i32);
    }
    let mut earlier = vec![id];
    let mut proto = header.proto;
    while let Some(id) = proto {
        let hidden = |name| {
            earlier
                .iter()
                .any(|&object| own_entry(vm, object, name).is_some())
        };
        let mut inherited = Vec::new();
        let plain = visit_plain(vm, id, |property| {
            if property.flags.contains(PropertyFlags::ENUMERABLE) && !hidden(property.name) {
                inherited.push(property.name);
            }
        });
        if !plain {
            return None;
        }
        if !inherited.is_empty() {
            shape = NO_SHAPE;
            names.extend(inherited.into_iter().rev());
        }
        earlier.push(id);
        proto = vm.heap.proto_of(id);
    }
    let mut state = Vec::with_capacity(names.len() + FOR_IN_KEYS as usize);
    state.extend([source, Value::from_i32(FOR_IN_KEYS as i32), shape]);
    for name in names {
        let key = property::atom_key_value(vm, name);
        vm.root_temp(key);
        state.push(key);
    }
    Some(state)
}

pub(super) fn for_in_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: ObjectId,
) -> Result<(Value, bool), JsError> {
    let invalid = || JsError::new(ErrorKind::InternalError, "invalid for-in state");
    let elements = vm.heap.header(state).elements.ok_or_else(invalid)?;
    let read = |vm: &Vm, index: u32| vm.heap.elements.get_elem(elements, index);
    let target = read(vm, 0).ok_or_else(invalid)?;
    let cursor = read(vm, FOR_IN_CURSOR).and_then(Value::as_i32);
    let mut cursor = cursor.ok_or_else(invalid)? as u32;
    let shape = target.as_object().map(|id| vm.heap.shape_of(id).0 as i32);
    let keeps_names = shape.is_some() && shape == read(vm, FOR_IN_SHAPE).and_then(Value::as_i32);
    if keeps_names {
        let key = read(vm, cursor);
        let position = Value::from_i32(cursor as i32 + 1);
        vm.heap.elements.set_elem(elements, FOR_IN_CURSOR, position);
        return Ok((key.unwrap_or(Value::UNDEFINED), key.is_none()));
    }
    while let Some(key) = read(vm, cursor) {
        cursor += 1;
        let Some(id) = key.as_string() else {
            continue;
        };
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let atom = vm.atoms.intern(&text);
        // The body may have deleted a key that the loop has not reached yet.
        // The specification says that such a key must not be visited.
        if property_cold::has_property_full(vm, host, target, atom)? {
            let position = Value::from_i32(cursor as i32);
            vm.heap.elements.set_elem(elements, FOR_IN_CURSOR, position);
            return Ok((key, false));
        }
    }
    Ok((Value::UNDEFINED, true))
}
