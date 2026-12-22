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
use crate::vm::{ELEMENT_ACCESS_WORK, Vm, delete_property, get_own_property_desc, set_property};

use super::proxy;
use super::proxy::{
    call_function, construct_function, create_list_from_array_like, from_property_descriptor,
    is_callable_value, is_compatible_descriptor, is_constructor_value, merge_descriptor,
    to_property_descriptor,
};
pub(crate) fn key_to_atom(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<Atom> {
    super::object::property_key_atom(vm, host, key)
}
use super::{FALSE, R, TRUE, arg, fresh_object, make_array_owned, method, sval, with_roots};

#[path = "reflect_ta.rs"]
mod reflect_ta;
pub(crate) use reflect_ta::own_index_count;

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
    super::object::parse_index_string(vm.atoms.resolve(atom)?)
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
    None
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
    let header = crate::vm::observe_closure_meta(vm, id, header, atom);
    if reflect_ta::is_typed_numeric_key(vm, id, atom) {
        return reflect_ta::own_descriptor(vm, host, id, atom);
    }
    if header.kind == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && let Some((flags, value)) = crate::vm::arguments::mapped_props(vm, id, index)
    {
        return Ok(Some(PropDesc::data(
            value,
            flags.is_writable(),
            flags.contains(PropertyFlags::ENUMERABLE),
            flags.contains(PropertyFlags::CONFIGURABLE),
        )));
    }
    if let Some(index) = atom_index(vm, atom)
        && let Some(value) = dense_element(vm, header, index)
    {
        let flags = crate::vm::property_cold::element_flags(header);
        let configurable = flags.contains(PropertyFlags::CONFIGURABLE);
        return Ok(Some(PropDesc::data(
            value,
            flags.is_writable(),
            true,
            configurable,
        )));
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        let value = crate::vm::property::current_array_length(vm, id, header, atom);
        let writable = super::object::array_length::array_length_writable(vm, id, atom);
        return Ok(Some(PropDesc::data(value, writable, false, false)));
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
            if vm.heap.header(obj).kind == ObjectKind::Host {
                let h = vm.heap.header(obj).host_handle();
                return host.host_get_prop(vm, h, receiver, atom);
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
        if vm.heap.header(obj).kind == ObjectKind::Host {
            let h = vm.heap.header(obj).host_handle();
            let key = super::object::key_value(vm, super::object::KeyKind::Atom(atom));
            return host.host_has_prop(vm, h, key);
        }
        if reflect_ta::is_typed_numeric_key(vm, obj, atom) {
            return crate::vm::has_property(vm, host, Value::from_object(obj), atom);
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
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
        return false;
    };
    let changed = kind.get(index).is_some();
    if !changed {
        return false;
    }
    kind.promote_to_values();
    match &mut *kind {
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
    if vm.heap.kind_of(id) == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && let Some((flags, _)) = crate::vm::arguments::mapped_props(vm, id, index)
    {
        if !flags.contains(PropertyFlags::CONFIGURABLE) {
            return Ok(false);
        }
        crate::vm::arguments::clear_mapping(vm, id, index);
        return delete_property(vm, host, target, atom);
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
    {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else {
            return Err(type_error("invalid dictionary object"));
        };
        dict.insert(atom, flags, value, setter);
    }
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
    if reflect_ta::is_typed_numeric_key(vm, id, atom) {
        return reflect_ta::define_own(vm, host, id, atom, desc);
    }
    if vm.heap.kind_of(id) == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && crate::vm::arguments::is_mapped(vm, id, index)
    {
        let desc = crate::builtins::object::Desc {
            value: desc.value,
            get: desc.get,
            set: desc.set,
            writable: desc.writable,
            enumerable: desc.enumerable,
            configurable: desc.configurable,
        };
        return crate::builtins::object::define_mapped_index(vm, id, index, &desc);
    }
    if vm.heap.header(id).kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        let desc = crate::builtins::object::Desc {
            value: desc.value,
            get: desc.get,
            set: desc.set,
            writable: desc.writable,
            enumerable: desc.enumerable,
            configurable: desc.configurable,
        };
        return crate::builtins::object::array_length::define_array_length(
            vm, host, id, atom, &desc,
        );
    }
    let current = ordinary_own_descriptor(vm, host, id, atom)?;
    if let Some(current) = &current {
        let configurable = current.configurable == Some(true);
        if !configurable && !is_compatible_descriptor(vm, true, desc, Some(current)) {
            return Ok(false);
        }
        let merged = merge_descriptor(current, desc);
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
    if vm.heap.kind_of(id) == ObjectKind::Host {
        let key = super::object::key_value(vm, super::object::KeyKind::Atom(atom));
        return host.host_define_own_prop(vm, vm.heap.header(id).host_handle(), key, *desc);
    }
    let defined = ordinary_define_own(vm, host, id, atom, desc)?;
    if defined {
        crate::vm::sync_global_definition(vm, id, atom);
    }
    Ok(defined)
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
            if vm.heap.header(obj).kind == ObjectKind::Host {
                let handle = vm.heap.header(obj).host_handle();
                let Some(desc) = ordinary_own_descriptor(vm, host, obj, atom)? else {
                    current = host.host_get_proto(vm, handle)?;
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
            if reflect_ta::is_typed_numeric_key(vm, obj, atom) {
                if receiver.as_object() == Some(obj) {
                    return set_property(vm, host, Value::from_object(obj), atom, value, false);
                }
                if !crate::vm::has_property(vm, host, Value::from_object(obj), atom)? {
                    return Ok(true);
                }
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
    crate::vm::materialize_closure_meta(vm, id);
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_own_keys(vm, header.host_handle());
    }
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
    let typed_count = reflect_ta::own_index_count(vm, id);
    let slots = typed_count.map_or_else(|| element_slots(vm, header), u64::from);
    // A typed array's keys cost fuel before its index list or key strings are allocated.
    // Holes count as scanned slots, and a sparse map counts its entries, not its length.
    vm.charge_work((slots + atoms.len() as u64) * ELEMENT_ACCESS_WORK)?;
    let (dense_len, listed) = own_indices(vm, id, header, typed_count);
    let mut strings: Vec<Atom> = Vec::new();
    if header.kind == ObjectKind::Array {
        strings.push(vm.atoms.intern("length"));
    }
    let mut symbols: Vec<Atom> = Vec::new();
    let mut aliases: Vec<(u32, Atom)> = Vec::new();
    for atom in atoms {
        if crate::vm::is_private_atom(atom) {
            continue;
        }
        if atom.is_symbol() {
            symbols.push(atom);
        } else if let Some(index) = atom_index(vm, atom) {
            aliases.push((index, atom));
        } else {
            strings.push(atom);
        }
    }
    if header.kind == ObjectKind::Closure {
        let first = ["length", "name"].map(|text| vm.atoms.intern(text));
        strings.sort_by_key(|atom| first.iter().position(|key| key == atom).unwrap_or(2));
    }
    aliases.sort_by_key(|alias| alias.0);
    aliases.dedup_by_key(|alias| alias.0);
    let others = listed.len() + aliases.len() + strings.len() + symbols.len() + 1;
    let mut keys: Vec<Value> = Vec::with_capacity((dense_len as usize).saturating_add(others));
    let indices = (0..dense_len).chain(listed);
    let saw_max_index = push_index_keys(vm, &mut keys, indices, &aliases);
    let push_max = saw_max_index && !strings.contains(&vm.atoms.intern("4294967295"));
    for atom in strings {
        let key = atom_key(vm, atom);
        keys.push(key);
    }
    if push_max {
        keys.push(sval(vm, "4294967295"));
    }
    for atom in symbols {
        let key = atom_key(vm, atom);
        keys.push(key);
    }
    Ok(keys)
}
fn element_slots(vm: &Vm, header: ObjHeader) -> u64 {
    let Some(elements) = header.elements else {
        return 0;
    };
    match vm.heap.elements.get(elements) {
        Some(ElementsKind::Sparse(map)) => map.len() as u64,
        Some(kind) => u64::from(kind.len()),
        None => 0,
    }
}
/// Splits element indices into a `0..len` range and an ascending list, so dense storage
/// needs no index buffer; only holey and sparse storage fill the list.
fn own_indices(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    typed_count: Option<u32>,
) -> (u32, Vec<u32>) {
    let mapped: Vec<u32> = if header.kind == ObjectKind::Arguments {
        crate::vm::arguments::mapped_indices(vm, id)
    } else {
        Vec::new()
    };
    if let Some(count) = typed_count {
        return (count, mapped);
    }
    if header.kind == ObjectKind::Arguments {
        let mut present = mapped;
        if let Some(elements) = header.elements
            && let Some(kind) = vm.heap.elements.get(elements)
        {
            extend_present_indices(kind, &mut present);
        }
        present.sort_unstable();
        present.dedup();
        return (0, present);
    }
    let Some(elements) = header.elements else {
        return (0, Vec::new());
    };
    match vm.heap.elements.get(elements) {
        Some(ElementsKind::PackedValues(data)) if data.iter().any(|value| value.is_empty()) => {
            let mut present = Vec::new();
            for (index, value) in data.iter().enumerate() {
                if !value.is_empty() {
                    present.push(index as u32);
                }
            }
            (0, present)
        }
        Some(ElementsKind::Sparse(map)) => {
            let mut listed: Vec<u32> = map.keys().copied().collect();
            listed.sort_unstable();
            (0, listed)
        }
        Some(kind) => (kind.len(), Vec::new()),
        None => (0, Vec::new()),
    }
}
fn extend_present_indices(kind: &ElementsKind, present: &mut Vec<u32>) {
    match kind {
        ElementsKind::PackedI32(data) => present.extend(0..data.len() as u32),
        ElementsKind::PackedF64(data) => present.extend(0..data.len() as u32),
        ElementsKind::PackedValues(data) => {
            for (index, value) in data.iter().enumerate() {
                if !value.is_empty() {
                    present.push(index as u32);
                }
            }
        }
        ElementsKind::Sparse(map) => {
            present.extend(
                map.iter()
                    .filter(|(_, value)| !value.is_empty())
                    .map(|(index, _)| *index),
            );
        }
        ElementsKind::Empty => {}
    }
}

/// Element indices must arrive ascending and unique, so only the numeric atoms need sorting.
/// An atom naming an element's index is dropped: the element already supplied that key.
fn push_index_keys(
    vm: &mut Vm,
    keys: &mut Vec<Value>,
    indices: impl Iterator<Item = u32>,
    aliases: &[(u32, Atom)],
) -> bool {
    let mut aliases = aliases.iter().peekable();
    let mut saw_max_index = false;
    for index in indices {
        if index == u32::MAX {
            saw_max_index = true;
            continue;
        }
        while let Some(&(alias, atom)) = aliases.next_if(|&&(alias, _)| alias <= index) {
            if alias < index {
                keys.push(atom_key(vm, atom));
            }
        }
        keys.push(decimal_key(vm, index));
    }
    for &(_, atom) in aliases {
        keys.push(atom_key(vm, atom));
    }
    saw_max_index
}
fn decimal_key(vm: &mut Vm, index: u32) -> Value {
    let mut digits = [0u8; 10];
    let mut start = digits.len();
    let mut rest = index;
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    Value::from_string(vm.heap.strings.intern_latin1(&digits[start..]))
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
    if Some(id) == vm.intrinsics.object_proto {
        return Ok(proto.is_none());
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
            break;
        }
        cursor = vm.heap.header(current).proto;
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
    if vm.heap.header(id).kind == ObjectKind::TypedArray
        && super::object::typed_array_prevent_extensions_blocked(vm, id)
    {
        return Ok(false);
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
    let atom = key_to_atom(vm, host, arg(args, 1))?;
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
    let atom = key_to_atom(vm, host, arg(args, 1))?;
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
    let atom = key_to_atom(vm, host, arg(args, 1))?;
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
    let atom = key_to_atom(vm, host, arg(args, 1))?;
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
    let atom = key_to_atom(vm, host, arg(args, 1))?;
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
    let atom = key_to_atom(vm, host, arg(args, 1))?;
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
