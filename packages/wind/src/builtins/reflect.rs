// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Reflect` builtins and shared object internal-method helpers.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, delete_property, get_own_property_desc, set_property};

use super::proxy;
use super::proxy::{
    call_function, construct_function, create_list_from_array_like, from_property_descriptor,
    index_to_key, is_callable_value, is_compatible_descriptor, is_constructor_value,
    merge_descriptor, to_property_descriptor,
};
pub(crate) fn key_to_atom(vm: &mut Vm, key: Value) -> R<Atom> {
    super::object::property_key_atom(vm, key)
}
use super::{FALSE, R, TRUE, arg, fresh_object, make_array_owned, method, sval, with_roots};

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}
pub(crate) fn bool_value(value: bool) -> Value {
    if value { TRUE } else { FALSE }
}
pub(crate) fn desc_is_accessor(desc: &PropDesc) -> bool {
    desc.get.is_some() || desc.set.is_some()
}
pub(crate) fn desc_is_data(desc: &PropDesc) -> bool {
    desc.value.is_some() || desc.writable.is_some()
}
pub(crate) fn desc_is_generic(desc: &PropDesc) -> bool {
    !desc_is_accessor(desc) && !desc_is_data(desc)
}
pub(crate) fn complete_descriptor(mut desc: PropDesc) -> PropDesc {
    if desc_is_accessor(&desc) {
        desc.get.get_or_insert(Value::UNDEFINED);
        desc.set.get_or_insert(Value::UNDEFINED);
    } else {
        desc.value.get_or_insert(Value::UNDEFINED);
        desc.writable.get_or_insert(false);
    }
    desc.enumerable.get_or_insert(false);
    desc.configurable.get_or_insert(false);
    desc
}
fn require_object(value: Value) -> R<Value> {
    object_id(value)?;
    Ok(value)
}
fn object_id(value: Value) -> R<ObjectId> {
    value
        .as_object()
        .ok_or_else(|| type_error("target is not an object"))
}
pub(crate) fn atom_text_is(vm: &Vm, atom: Atom, name: &str) -> bool {
    vm.atoms.resolve(atom).is_some_and(|text| text == name)
}
pub(crate) fn atom_key(vm: &mut Vm, atom: Atom) -> Value {
    if let Some(symbol) = atom.symbol_id() {
        return Value::from_symbol(symbol);
    }
    let text = vm.atoms.resolve(atom).unwrap_or("").to_owned();
    sval(vm, &text)
}
pub(crate) fn is_proxy(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY
}
fn atom_index(vm: &Vm, atom: Atom) -> Option<u32> {
    let text = vm.atoms.resolve(atom)?;
    if text.is_empty() || text.len() > 10 || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    let value: u32 = text.parse().ok()?;
    (value != u32::MAX).then_some(value)
}
fn read_slot(vm: &Vm, id: ObjectId, header: ObjHeader, offset: u16) -> Value {
    if offset < u16::from(header.inline_cap) {
        return vm
            .heap
            .get_inline(id, offset as u8)
            .unwrap_or(Value::UNDEFINED);
    }
    let overflow = offset - u16::from(header.inline_cap);
    vm.heap
        .overflows
        .get_raw(header.aux)
        .and_then(|values| values.get(overflow as usize).copied())
        .unwrap_or(Value::UNDEFINED)
}
pub(crate) fn shape_props(vm: &Vm, mut cursor: ShapeId) -> Vec<(Atom, u16, PropertyFlags)> {
    let mut entries = Vec::new();
    while cursor.is_dynamic() {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            break;
        };
        let slot = shape.last_slot();
        entries.push((shape.last_atom(), slot.offset, slot.flags));
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    entries.reverse();
    entries
}
pub(crate) fn ensure_dict(vm: &mut Vm, id: ObjectId) -> R<u32> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        return Ok(header.aux);
    }
    let mut dict = DictObject::new();
    for (atom, offset, flags) in shape_props(vm, header.shape) {
        let value = read_slot(vm, id, header, offset);
        dict.insert(atom, flags, value, Value::UNDEFINED);
    }
    if header.aux != 0 && header.shape.is_dynamic() {
        vm.heap.overflows.free_raw(header.aux);
    }
    let raw = vm.heap.alloc_dict(dict);
    let mut next = header;
    next.shape = ShapeId::DICT;
    next.aux = raw.raw();
    vm.heap.set_header(id, &next);
    Ok(raw.raw())
}
fn dense_element(vm: &Vm, header: ObjHeader, index: u32) -> Option<Value> {
    let elements = header.elements?;
    let value = vm.heap.elements.get_elem(elements, index)?;
    (!value.is_empty()).then_some(value)
}
fn synthetic_own_descriptor(vm: &mut Vm, header: ObjHeader, atom: Atom) -> Option<PropDesc> {
    if header.kind == ObjectKind::RegExp && atom_text_is(vm, atom, "lastIndex") {
        return Some(PropDesc::data(Value::from_i32(0), true, false, false));
    }
    let is_length = atom_text_is(vm, atom, "length");
    let is_name = atom_text_is(vm, atom, "name");
    if header.kind != ObjectKind::Closure || !(is_length || is_name) {
        return None;
    }
    let body = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
        .and_then(|chunk| vm.chunks.get(chunk))
        .and_then(|entry| entry.as_resident());
    if is_length {
        let length = body.map_or(0, |body| i32::from(body.param_count));
        return Some(PropDesc::data(Value::from_i32(length), false, false, true));
    }
    let name = body
        .and_then(|body| vm.atoms.resolve(body.name))
        .unwrap_or("")
        .to_owned();
    Some(PropDesc::data(sval(vm, &name), false, false, true))
}
pub(crate) fn ordinary_own_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<Option<PropDesc>> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let key = atom_key(vm, atom);
        return get_own_property_desc(vm, host, Value::from_object(id), key);
    }
    if let Some(index) = atom_index(vm, atom)
        && let Some(value) = dense_element(vm, header, index)
    {
        return Ok(Some(PropDesc::data(value, true, true, true)));
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        let length = header
            .elements
            .map_or(0, |elements| vm.heap.elements.len(elements));
        let value = Value::from_number(f64::from(length));
        return Ok(Some(PropDesc::data(value, true, false, false)));
    }
    if header.shape == ShapeId::DICT {
        let Some(entry) = vm
            .heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(atom))
            .copied()
        else {
            return Ok(synthetic_own_descriptor(vm, header, atom));
        };
        let flags = entry.flags;
        let enumerable = flags.contains(PropertyFlags::ENUMERABLE);
        let configurable = flags.contains(PropertyFlags::CONFIGURABLE);
        if flags.is_accessor() {
            return Ok(Some(PropDesc::accessor(
                entry.value,
                entry.setter,
                enumerable,
                configurable,
            )));
        }
        return Ok(Some(PropDesc::data(
            entry.value,
            flags.is_writable(),
            enumerable,
            configurable,
        )));
    }
    if header.shape == ShapeId::PROXY {
        return Ok(None);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(synthetic_own_descriptor(vm, header, atom));
    };
    let value = read_slot(vm, id, header, slot.offset);
    let enumerable = slot.flags.contains(PropertyFlags::ENUMERABLE);
    let configurable = slot.flags.contains(PropertyFlags::CONFIGURABLE);
    Ok(Some(PropDesc::data(
        value,
        slot.flags.is_writable(),
        enumerable,
        configurable,
    )))
}
pub(crate) fn object_get_own_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
) -> R<Option<PropDesc>> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_get_own_property_descriptor(vm, host, id, atom);
    }
    ordinary_own_descriptor(vm, host, id, atom)
}
pub(crate) fn object_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    receiver: Value,
) -> R<Value> {
    let id = object_id(target)?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(receiver);
        let mut current = Some(id);
        while let Some(obj) = current {
            if is_proxy(vm, obj) {
                return proxy::proxy_get(vm, host, obj, atom, receiver);
            }
            if let Some(desc) = ordinary_own_descriptor(vm, host, obj, atom)? {
                if !desc_is_accessor(&desc) {
                    return Ok(desc.value.unwrap_or(Value::UNDEFINED));
                }
                let getter = desc.get.unwrap_or(Value::UNDEFINED);
                if !is_callable_value(vm, getter) {
                    return Ok(Value::UNDEFINED);
                }
                return call_function(vm, host, getter, receiver, &[]);
            }
            current = vm.heap.header(obj).proto;
        }
        Ok(Value::UNDEFINED)
    })
}
pub(crate) fn object_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
) -> R<bool> {
    let id = object_id(target)?;
    let mut current = Some(id);
    while let Some(obj) = current {
        if is_proxy(vm, obj) {
            return proxy::proxy_has(vm, host, obj, atom);
        }
        if ordinary_own_descriptor(vm, host, obj, atom)?.is_some() {
            return Ok(true);
        }
        current = vm.heap.header(obj).proto;
    }
    Ok(false)
}
fn delete_dense(vm: &mut Vm, id: ObjectId, index: u32) -> bool {
    let header = vm.heap.header(id);
    let Some(elements) = header.elements else {
        return false;
    };
    let Some(kind) = vm.heap.elements.get_mut(elements) else {
        return false;
    };
    let changed = kind.get(index).is_some();
    if !changed {
        return false;
    }
    kind.promote_to_values();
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
    true
}
pub(crate) fn object_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_delete_property(vm, host, id, atom);
    }
    if let Some(desc) = ordinary_own_descriptor(vm, host, id, atom)?
        && !desc.configurable.unwrap_or(false)
    {
        return Ok(false);
    }
    if let Some(index) = atom_index(vm, atom)
        && delete_dense(vm, id, index)
    {
        return Ok(true);
    }
    delete_property(vm, host, target, atom)
}
fn write_descriptor(vm: &mut Vm, id: ObjectId, atom: Atom, desc: &PropDesc) -> R<()> {
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable.unwrap_or(false) {
        flags = flags.union(PropertyFlags::ENUMERABLE);
    }
    if desc.configurable.unwrap_or(false) {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    let (value, setter) = if desc_is_accessor(desc) {
        flags = flags.union(PropertyFlags::ACCESSOR);
        (
            desc.get.unwrap_or(Value::UNDEFINED),
            desc.set.unwrap_or(Value::UNDEFINED),
        )
    } else {
        if desc.writable.unwrap_or(false) {
            flags = flags.union(PropertyFlags::WRITABLE);
        }
        (desc.value.unwrap_or(Value::UNDEFINED), Value::UNDEFINED)
    };
    if let Some(index) = atom_index(vm, atom)
        && !desc_is_accessor(desc)
        && (vm.heap.header(id).kind == ObjectKind::Array || vm.heap.header(id).elements.is_some())
    {
        let mut header = vm.heap.header(id);
        let elements = match header.elements {
            Some(elements) => elements,
            None => {
                let elements = vm.heap.alloc_elements(ElementsKind::Empty);
                header.elements = Some(elements);
                vm.heap.set_header(id, &header);
                elements
            }
        };
        vm.heap.elements.set_elem(elements, index, value);
        return Ok(());
    }
    let raw = ensure_dict(vm, id)?;
    let Some(dict) = vm.heap.dicts.get_raw_mut(raw) else {
        return Err(type_error("invalid dictionary object"));
    };
    dict.insert(atom, flags, value, setter);
    let header = vm.heap.header(id);
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Ok(())
}
fn ordinary_define_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    let current = ordinary_own_descriptor(vm, host, id, atom)?;
    if let Some(current) = &current {
        if !is_compatible_descriptor(vm, true, desc, Some(current)) {
            return Ok(false);
        }
        let merged = merge_descriptor(current, desc);
        if vm.heap.header(id).kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
            let value = merged.value.unwrap_or(Value::UNDEFINED);
            return set_property(vm, host, Value::from_object(id), atom, value, false);
        }
        write_descriptor(vm, id, atom, &merged)?;
        return Ok(true);
    }
    if !vm.heap.header(id).is_extensible() {
        return Ok(false);
    }
    let full = complete_descriptor(*desc);
    write_descriptor(vm, id, atom, &full)?;
    Ok(true)
}
pub(crate) fn object_define_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_define_own_property(vm, host, id, atom, desc);
    }
    ordinary_define_own(vm, host, id, atom, desc)
}
pub(crate) fn object_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
    receiver: Value,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_set(vm, host, id, atom, value, receiver);
    }
    if receiver.as_object() == Some(id) {
        return set_property(vm, host, target, atom, value, false);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(value);
        vm.root_temp(receiver);
        let mut writable = true;
        let mut current = Some(id);
        while let Some(obj) = current {
            if is_proxy(vm, obj) {
                return proxy::proxy_set(vm, host, obj, atom, value, receiver);
            }
            let Some(desc) = ordinary_own_descriptor(vm, host, obj, atom)? else {
                current = vm.heap.header(obj).proto;
                continue;
            };
            if desc_is_accessor(&desc) {
                let setter = desc.set.unwrap_or(Value::UNDEFINED);
                if !is_callable_value(vm, setter) {
                    return Ok(false);
                }
                let _ = call_function(vm, host, setter, receiver, &[value])?;
                return Ok(true);
            }
            writable = desc.writable.unwrap_or(false);
            break;
        }
        if !writable || !receiver.is_object() {
            return Ok(false);
        }
        let existing = object_get_own_descriptor(vm, host, receiver, atom)?;
        match existing {
            None => object_define_own(
                vm,
                host,
                receiver,
                atom,
                &PropDesc::data(value, true, true, true),
            ),
            Some(desc) if desc_is_accessor(&desc) || !desc.writable.unwrap_or(false) => Ok(false),
            Some(_) => object_define_own(
                vm,
                host,
                receiver,
                atom,
                &PropDesc {
                    value: Some(value),
                    ..PropDesc::default()
                },
            ),
        }
    })
}
pub(crate) fn object_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<Vec<Value>> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_own_keys(vm, host, id);
    }
    let header = vm.heap.header(id);
    let mut dense_indices: Vec<u32> = Vec::new();
    if let Some(elements) = header.elements {
        match vm.heap.elements.get(elements) {
            Some(ElementsKind::PackedI32(data)) => {
                dense_indices.extend(0..data.len() as u32);
            }
            Some(ElementsKind::PackedF64(data)) => {
                dense_indices.extend(0..data.len() as u32);
            }
            Some(ElementsKind::PackedValues(data)) => {
                for (index, value) in data.iter().enumerate() {
                    if !value.is_empty() {
                        dense_indices.push(index as u32);
                    }
                }
            }
            Some(ElementsKind::Sparse(map)) => {
                dense_indices.extend(map.keys().copied());
            }
            _ => {}
        }
    }
    let saw_max_index = dense_indices.contains(&u32::MAX);
    dense_indices.retain(|&index| index != u32::MAX);
    let mut numbered: Vec<(u32, Value)> = Vec::new();
    for index in dense_indices {
        let key = index_to_key(vm, index);
        numbered.push((index, key));
    }
    let mut strings: Vec<Atom> = Vec::new();
    if header.kind == ObjectKind::Array {
        strings.push(vm.atoms.intern("length"));
    }
    let mut symbols: Vec<Atom> = Vec::new();
    let atoms: Vec<Atom> = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .map(|dict| dict.iter().map(|entry| entry.atom).collect())
            .unwrap_or_default()
    } else {
        shape_props(vm, header.shape)
            .into_iter()
            .map(|(atom, _, _)| atom)
            .collect()
    };
    for atom in atoms {
        if atom.is_symbol() {
            symbols.push(atom);
        } else if let Some(index) = atom_index(vm, atom) {
            let key = atom_key(vm, atom);
            numbered.push((index, key));
        } else {
            strings.push(atom);
        }
    }
    numbered.sort_by_key(|&(index, _)| index);
    let mut keys: Vec<Value> = Vec::with_capacity(numbered.len() + strings.len() + symbols.len());
    let mut previous: Option<u32> = None;
    for (index, key) in numbered {
        if previous != Some(index) {
            keys.push(key);
            previous = Some(index);
        }
    }
    let max_in_strings = strings.contains(&vm.atoms.intern("4294967295"));
    for atom in strings {
        let key = atom_key(vm, atom);
        keys.push(key);
    }
    if saw_max_index && !max_in_strings {
        keys.push(sval(vm, "4294967295"));
    }
    for atom in symbols {
        let key = atom_key(vm, atom);
        keys.push(key);
    }
    Ok(keys)
}
pub(crate) fn object_get_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<Option<ObjectId>> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_get_prototype_of(vm, host, id);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_get_proto(vm, header.host_handle());
    }
    Ok(header.proto)
}
pub(crate) fn object_set_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    proto: Option<ObjectId>,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_set_prototype_of(vm, host, id, proto);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_set_proto(vm, header.host_handle(), proto);
    }
    if header.proto == proto {
        return Ok(true);
    }
    if !header.is_extensible() {
        return Ok(false);
    }
    let mut cursor = proto;
    while let Some(current) = cursor {
        if current == id {
            return Ok(false);
        }
        if is_proxy(vm, current) {
            cursor = proxy::proxy_get_prototype_of(vm, host, current)?;
        } else {
            cursor = vm.heap.header(current).proto;
        }
    }
    let mut next = header;
    next.proto = proto;
    vm.heap.set_header(id, &next);
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Ok(true)
}
pub(crate) fn object_is_extensible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_is_extensible(vm, host, id);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_is_extensible(vm, header.host_handle());
    }
    Ok(header.is_extensible())
}
pub(crate) fn object_prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> R<bool> {
    let id = object_id(target)?;
    if is_proxy(vm, id) {
        return proxy::proxy_prevent_extensions(vm, host, id);
    }
    let mut header = vm.heap.header(id);
    header.flags &= !FLAG_EXTENSIBLE;
    vm.heap.set_header(id, &header);
    Ok(true)
}
fn reflect_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = arg(args, 0);
    if !is_callable_value(vm, target) {
        return Err(type_error("target is not callable"));
    }
    let this_arg = arg(args, 1);
    let values = create_list_from_array_like(vm, host, arg(args, 2), false)?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(this_arg);
        for &value in &values {
            vm.root_temp(value);
        }
        call_function(vm, host, target, this_arg, &values)
    })
}
fn reflect_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = arg(args, 0);
    if !is_constructor_value(vm, target) {
        return Err(type_error("target is not a constructor"));
    }
    let values = create_list_from_array_like(vm, host, arg(args, 1), false)?;
    let new_target = if args.len() > 2 { args[2] } else { target };
    if !is_constructor_value(vm, new_target) {
        return Err(type_error("newTarget is not a constructor"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(new_target);
        for &value in &values {
            vm.root_temp(value);
        }
        construct_function(vm, host, target, &values, new_target)
    })
}
fn reflect_define_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let atom = key_to_atom(vm, arg(args, 1))?;
    with_roots(vm, |vm| {
        let desc = to_property_descriptor(vm, host, arg(args, 2))?;
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let result = object_define_own(vm, host, target, atom, &desc)?;
        Ok(bool_value(result))
    })
}
fn reflect_delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let atom = key_to_atom(vm, arg(args, 1))?;
    let result = object_delete(vm, host, target, atom)?;
    Ok(bool_value(result))
}
fn reflect_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let atom = key_to_atom(vm, arg(args, 1))?;
    let receiver = if args.len() > 2 { args[2] } else { target };
    object_get(vm, host, target, atom, receiver)
}
fn reflect_get_own_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let atom = key_to_atom(vm, arg(args, 1))?;
    let Some(desc) = object_get_own_descriptor(vm, host, target, atom)? else {
        return Ok(Value::UNDEFINED);
    };
    from_property_descriptor(vm, host, &desc)
}
fn reflect_get_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let proto = object_get_proto(vm, host, target)?;
    Ok(proto.map_or(Value::NULL, Value::from_object))
}
fn reflect_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let atom = key_to_atom(vm, arg(args, 1))?;
    let result = object_has(vm, host, target, atom)?;
    Ok(bool_value(result))
}
fn reflect_is_extensible(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let result = object_is_extensible(vm, host, target)?;
    Ok(bool_value(result))
}
fn reflect_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let keys = object_own_keys(vm, host, target)?;
    make_array_owned(vm, keys)
}
fn reflect_prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let result = object_prevent_extensions(vm, host, target)?;
    Ok(bool_value(result))
}
fn reflect_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let atom = key_to_atom(vm, arg(args, 1))?;
    let value = arg(args, 2);
    let receiver = if args.len() > 3 { args[3] } else { target };
    let result = object_set(vm, host, target, atom, value, receiver)?;
    Ok(bool_value(result))
}
fn reflect_set_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = require_object(arg(args, 0))?;
    let proto = arg(args, 1);
    if !proto.is_object() && !proto.is_null() {
        return Err(type_error("prototype must be an object or null"));
    }
    let result = object_set_proto(vm, host, target, proto.as_object())?;
    Ok(bool_value(result))
}

/// Installs the global `Reflect` object and its thirteen methods.
pub fn install_reflect_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let base = vm.enter_roots();
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let reflect = Value::from_object(id);
    vm.root_temp(reflect);
    method(vm, host, reflect, "apply", reflect_apply);
    method(vm, host, reflect, "construct", reflect_construct);
    method(vm, host, reflect, "defineProperty", reflect_define_property);
    method(vm, host, reflect, "deleteProperty", reflect_delete_property);
    method(vm, host, reflect, "get", reflect_get);
    method(
        vm,
        host,
        reflect,
        "getOwnPropertyDescriptor",
        reflect_get_own_property_descriptor,
    );
    method(
        vm,
        host,
        reflect,
        "getPrototypeOf",
        reflect_get_prototype_of,
    );
    method(vm, host, reflect, "has", reflect_has);
    method(vm, host, reflect, "isExtensible", reflect_is_extensible);
    method(vm, host, reflect, "ownKeys", reflect_own_keys);
    method(
        vm,
        host,
        reflect,
        "preventExtensions",
        reflect_prevent_extensions,
    );
    method(vm, host, reflect, "set", reflect_set);
    method(
        vm,
        host,
        reflect,
        "setPrototypeOf",
        reflect_set_prototype_of,
    );
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "Reflect");
    vm.root_temp(tag);
    let _ = super::object::define_data(vm, id, tag_atom, tag, PropertyFlags::CONFIGURABLE);
    super::object::install_stdlib_tags(vm, host);
    let atom = vm.atoms.intern("Reflect");
    vm.declare_global(atom, reflect, true);
    vm.exit_roots(base);
}
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::error::ErrorKind;
    use crate::{Engine, RealmSnapshot};
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"))
    }
    fn eval_err(source: &str) -> ErrorKind {
        let snapshot = RealmSnapshot::shared().expect("snapshot");
        let mut engine = Engine::from_snapshot(snapshot);
        engine.eval_value(source).expect_err("expected error").kind
    }
    #[test]
    fn reflect_methods_cover_all_thirteen_operations_on_ordinary_objects() {
        let source = r#"
var proto = {}; var o = { a: 1 }; var ok = true; ok = ok && Reflect.getPrototypeOf(o) !== proto; ok = ok && Reflect.setPrototypeOf(o, proto) === true && Reflect.getPrototypeOf(o) === proto; ok = ok && Reflect.get(o, "a") === 1; ok = ok && Reflect.set(o, "b", 2) === true && Reflect.get(o, "b") === 2; ok = ok && Reflect.has(o, "a") === true && Reflect.has(o, "z") === false; ok = ok && Reflect.deleteProperty(o, "b") === true && Reflect.has(o, "b") === false; ok = ok && Reflect.defineProperty(o, "c", { value: 3, writable: true, enumerable: true, configurable: true }) === true; var d = Reflect.getOwnPropertyDescriptor(o, "c"); ok = ok && d.value === 3 && d.writable === true && d.enumerable === true && d.configurable === true; ok = ok && Reflect.getOwnPropertyDescriptor(o, "missing") === undefined; ok = ok && Reflect.isExtensible(o) === true; ok = ok && Reflect.preventExtensions(o) === true && Reflect.isExtensible(o) === false; ok = ok && Reflect.set(o, "fresh", 8) === false; ok = ok && Reflect.ownKeys(o).join(",") === "a,c"; ok = ok && Reflect.apply(function(a, b) { return a + b; }, null, [2, 4]) === 6; var C = function(x) { this.x = x; }; var instance = Reflect.construct(C, [9]); ok = ok && Reflect.get(instance, "x") === 9;
ok && typeof Reflect.set === "function" && Reflect.ownKeys(Reflect).length === 14 ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_traps_cover_all_thirteen_operations() {
        let source = r#"
var log = []; var target = { a: 1 }; var handler = {
  get: function(t, k, r) { log.push("get:" + k); return 11; },
  set: function(t, k, v, r) { log.push("set:" + k); return true; },
  has: function(t, k) { log.push("has:" + k); return true; },
  deleteProperty: function(t, k) { log.push("del:" + k); return true; },
  getOwnPropertyDescriptor: function(t, k) { log.push("gopd:" + k); return { value: 5, writable: true, enumerable: true, configurable: true }; },
  defineProperty: function(t, k, d) { log.push("def:" + k); return true; },
  ownKeys: function(t) { log.push("keys"); return ["a"]; },
  getPrototypeOf: function(t) { log.push("proto"); return null; },
  setPrototypeOf: function(t, v) { log.push("setproto"); return true; },
  isExtensible: function(t) { log.push("ext"); return true; },
  preventExtensions: function(t) { log.push("prev"); return false; }
}; var p = new Proxy(target, handler); var ok = Reflect.get(p, "a") === 11; ok = ok && Reflect.set(p, "x", 9) === true; ok = ok && Reflect.has(p, "missing") === true; ok = ok && Reflect.deleteProperty(p, "a") === true; ok = ok && Reflect.getOwnPropertyDescriptor(p, "a").value === 5; ok = ok && Reflect.defineProperty(p, "b", { value: 2, configurable: true }) === true; ok = ok && Reflect.ownKeys(p).join(",") === "a"; ok = ok && Reflect.getPrototypeOf(p) === null; ok = ok && Reflect.setPrototypeOf(p, null) === true; ok = ok && Reflect.isExtensible(p) === true; ok = ok && Reflect.preventExtensions(p) === false; var callable = function() { return 0; }; var callProxy = new Proxy(callable, {
  apply: function(t, th, a) { log.push("apply"); return a[0] + a[1]; },
  construct: function(t, a, nt) { log.push("construct"); return { value: a[0] }; }
}); ok = ok && Reflect.apply(callProxy, null, [2, 3]) === 5; ok = ok && Reflect.get(Reflect.construct(callProxy, [7]), "value") === 7; ok = ok && log.join(",") === "get:a,set:x,has:missing,del:a,gopd:a,def:b,keys,proto,setproto,ext,prev,apply,construct";
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_constructor_validates_and_missing_traps_forward() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var ok = throws(function() { new Proxy(1, {}); }); ok = ok && throws(function() { Proxy({}, {}); }); var target = { a: 1, b: 2 }; var p = new Proxy(target, {}); ok = ok && Reflect.get(p, "a") === 1; ok = ok && Reflect.set(p, "c", 3) === true && target.c === 3; ok = ok && Reflect.has(p, "c") === true; ok = ok && Reflect.deleteProperty(p, "b") === true && Reflect.has(target, "b") === false; ok = ok && Reflect.getPrototypeOf(p) === Reflect.getPrototypeOf(target); ok = ok && Reflect.ownKeys(p).join(",") === "a,c"; ok = ok && Reflect.defineProperty(p, "d", { value: 4, enumerable: true, configurable: true }) === true; ok = ok && Reflect.get(p, "d") === 4; ok = ok && Reflect.isExtensible(p) === true && Reflect.preventExtensions(p) === true; ok = ok && Reflect.isExtensible(target) === false && Reflect.ownKeys(p).join(",") === "a,c,d"; ok = ok && throws(function() { Reflect.apply(new Proxy({}, {}), null, []); }); ok = ok && throws(function() { Reflect.construct(new Proxy({}, {}), []); }); var badConstruct = new Proxy(function() {}, { construct: function() { return 1; } }); ok = ok && throws(function() { Reflect.construct(badConstruct, []); }); var proxyViaReflect = Reflect.construct(Proxy, [{ z: 9 }, {}]); ok = ok && Reflect.get(proxyViaReflect, "z") === 9;
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_revocable_revokes_all_operations_and_is_idempotent() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var r = Proxy.revocable({ a: 1 }, { get: function() { return 9; } }); var ok = r.proxy !== undefined && typeof r.revoke === "function"; ok = ok && Reflect.ownKeys(r).join(",") === "proxy,revoke"; ok = ok && Reflect.get(r.proxy, "a") === 9;
r.revoke(); ok = ok && throws(function() { Reflect.get(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.set(r.proxy, "a", 2); }); ok = ok && throws(function() { Reflect.has(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.deleteProperty(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.getOwnPropertyDescriptor(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.defineProperty(r.proxy, "a", { value: 1 }); }); ok = ok && throws(function() { Reflect.ownKeys(r.proxy); }); ok = ok && throws(function() { Reflect.getPrototypeOf(r.proxy); }); ok = ok && throws(function() { Reflect.setPrototypeOf(r.proxy, null); }); ok = ok && throws(function() { Reflect.isExtensible(r.proxy); }); ok = ok && throws(function() { Reflect.preventExtensions(r.proxy); }); ok = ok && r.revoke() === undefined; var rf = Proxy.revocable(function(a) { return a; }, {});
rf.revoke(); ok = ok && throws(function() { Reflect.apply(rf.proxy, null, [1]); }); ok = ok && throws(function() { Reflect.construct(rf.proxy, [1]); }); var r2 = Proxy.revocable({ a: 1 }, {}); var extracted = r2.revoke;
extracted(); ok = ok && throws(function() { Reflect.get(r2.proxy, "a"); });
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_enforces_trap_invariants() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var locked = {};
Reflect.defineProperty(locked, "locked", { value: 1, writable: false, enumerable: true, configurable: false }); var ok = throws(function() { Reflect.get(new Proxy(locked, { get: function() { return 2; } }), "locked"); }); ok = ok && Reflect.get(new Proxy(locked, { get: function() { return 1; } }), "locked") === 1; ok = ok && throws(function() { Reflect.set(new Proxy(locked, { set: function() { return true; } }), "locked", 2); }); ok = ok && Reflect.set(new Proxy(locked, { set: function() { return true; } }), "locked", 1) === true; var acc = {}; var getter = function() { return 4; };
Reflect.defineProperty(acc, "acc", { get: getter, enumerable: true, configurable: false }); ok = ok && throws(function() { Reflect.set(new Proxy(acc, { set: function() { return true; } }), "acc", 1); }); ok = ok && Reflect.get(new Proxy(acc, {}), "acc") === 4; ok = ok && throws(function() { Reflect.has(new Proxy(locked, { has: function() { return false; } }), "locked"); }); var sealed = {};
Reflect.preventExtensions(sealed); ok = ok && throws(function() { Reflect.has(new Proxy(sealed, { has: function() { return true; } }), "missing"); }); ok = ok && throws(function() { Reflect.deleteProperty(new Proxy(locked, { deleteProperty: function() { return true; } }), "locked"); }); ok = ok && throws(function() { Reflect.getOwnPropertyDescriptor(new Proxy(locked, { getOwnPropertyDescriptor: function() { return undefined; } }), "locked"); }); ok = ok && Reflect.getOwnPropertyDescriptor(new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return undefined; } }), "a") === undefined; ok = ok && throws(function() {
  Reflect.getOwnPropertyDescriptor(new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return { value: 1, writable: true, enumerable: true, configurable: false }; } }), "a");
}); ok = ok && throws(function() { Reflect.defineProperty(new Proxy(sealed, { defineProperty: function() { return true; } }), "x", { value: 1 }); }); ok = ok && throws(function() { Reflect.defineProperty(new Proxy({ a: 1 }, { defineProperty: function() { return true; } }), "a", { configurable: false }); }); ok = ok && throws(function() { Reflect.getPrototypeOf(new Proxy(sealed, { getPrototypeOf: function() { return null; } })); }); ok = ok && throws(function() { Reflect.setPrototypeOf(new Proxy(sealed, { setPrototypeOf: function() { return true; } }), {}); }); ok = ok && throws(function() { Reflect.isExtensible(new Proxy({}, { isExtensible: function() { return false; } })); }); ok = ok && throws(function() { Reflect.isExtensible(new Proxy(sealed, { isExtensible: function() { return true; } })); }); ok = ok && throws(function() { Reflect.preventExtensions(new Proxy({}, { preventExtensions: function() { return true; } })); });
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_enforces_own_keys_invariants() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var keyTarget = { a: 1 };
Reflect.preventExtensions(keyTarget); var ok = Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return ["a"]; } })).join(",") === "a"; ok = ok && throws(function() { Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return []; } })); }); ok = ok && throws(function() { Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return ["b"]; } })); }); ok = ok && throws(function() { Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return ["a", "a"]; } })); }); var locked = {};
Reflect.defineProperty(locked, "locked", { value: 1, writable: false, enumerable: true, configurable: false }); ok = ok && throws(function() { Reflect.ownKeys(new Proxy(locked, { ownKeys: function() { return []; } })); }); ok = ok && Reflect.ownKeys(new Proxy({ a: 1 }, { ownKeys: function() { return ["x", "y"]; } })).join(",") === "x,y"; ok = ok && throws(function() { Reflect.ownKeys(new Proxy({}, { ownKeys: function() { return [1]; } })); });
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn revoked_proxy_and_invariant_failures_are_type_errors() {
        assert_eq!(eval_err("var r = Proxy.revocable({}, {}); r.revoke(); Reflect.get(r.proxy, 'a')"), ErrorKind::TypeError);
        assert_eq!(eval_err("var t = {}; Reflect.defineProperty(t, 'x', { value: 1, writable: false, configurable: false }); Reflect.get(new Proxy(t, { get: function() { return 2; } }), 'x')"), ErrorKind::TypeError);
        assert_eq!(eval_err("new Proxy(1, {})"), ErrorKind::TypeError);
    }
    #[test]
    fn ordinary_objects_unchanged_negative_control() {
        let source = r#"
var o = { x: 1 };
o.y = 2;
delete o.x; var proto = {};
Reflect.setPrototypeOf(o, proto);
(o.y === 2 && !("x" in o) && o.z === undefined && Reflect.getPrototypeOf(o) === proto) ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
}
