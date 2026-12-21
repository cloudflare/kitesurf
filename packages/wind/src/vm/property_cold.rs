// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Cold ordinary-object dictionary, definition, and key-enumeration helpers.
use crate::atom::Atom;
use crate::builtins::proxy;
use crate::error::JsError;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjectKind, ObjHeader, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use super::Vm;
use super::property::{
    MISSING, array_length, atom_key_value, atom_text_is, bump_proto_if_needed,
    canonical_numeric_index, find_hidden, get_property, is_callable, is_integer_indexed,
    own_private, read_own_slot, shape_has_prop, type_error, typed_array_get,
    typed_numeric_index_valid, typed_view, write_own_slot,
};
fn is_proxy_object(header: ObjHeader) -> bool {
    header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY
}
fn normalize_proxy(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> ObjHeader {
    if header.shape != ShapeId::PROXY {
        return header;
    }
    // Lower the sentinel shape so writes reach proxy routing in try_set_own.
    let mut next = header;
    next.shape = ShapeId::EMPTY;
    vm.heap.set_header(id, &next);
    next
}
pub(crate) fn atom_index(vm: &Vm, atom: Atom) -> Option<u32> {
    let text = vm.atoms.resolve(atom)?;
    if text.is_empty() || text.len() > 10 || (text != "0" && text.starts_with('0')) {
        return None;
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let index = text.parse::<u32>().ok()?;
    (index != u32::MAX).then_some(index)
}
fn element_flags(header: ObjHeader) -> PropertyFlags {
    let mut flags = PropertyFlags::ENUMERABLE;
    if header.flags & FLAG_FROZEN == 0 {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    if header.flags & (FLAG_FROZEN | FLAG_SEALED) == 0 {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    flags
}
fn dense_element(vm: &Vm, header: ObjHeader, atom: Atom) -> Option<Value> {
    let index = atom_index(vm, atom)?;
    let elements = header.elements?;
    let value = vm.heap.elements.get_elem(elements, index)?;
    (!value.is_empty()).then_some(value)
}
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
pub(super) fn get_hidden_private(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    let by_recv = if recv.is_empty() {
        None
    } else {
        recv.as_object().and_then(|id| find_hidden(vm, id, atom))
    };
    let owner = by_recv.or_else(|| {
        let frame = vm.frames.last().copied()?;
        let proto = super::call::fast_prototype(vm, frame.closure, vm.atom_prototype)??;
        own_private(vm, proto, atom).map(|_| proto)
    });
    let Some(owner) = owner else {
        return Ok(Value::UNDEFINED);
    };
    let (flags, value, _) = own_private(vm, owner, atom).unwrap_or(MISSING);
    if flags.is_accessor() && is_callable(vm, value) {
        return vm.call_value(value, recv, &[], host);
    }
    Ok(value)
}
pub(super) fn private_dict_mut(vm: &mut Vm, id: ObjectId) -> Result<&mut DictObject, JsError> {
    convert_to_dict(vm, id)?;
    let raw = vm.heap.header(id).aux;
    vm.heap
        .dicts
        .get_raw_mut(raw)
        .ok_or_else(|| type_error("invalid dict"))
}
pub(super) fn convert_to_dict(vm: &mut Vm, id: ObjectId) -> Result<(), JsError> {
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
    if super::call_cold::is_user_private(vm, atom) {
        return super::call_cold::def_private(vm, id, atom, value, flags);
    }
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
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        let desc = PropDesc::data(
            value,
            flags.is_writable(),
            flags.contains(PropertyFlags::ENUMERABLE),
            flags.contains(PropertyFlags::CONFIGURABLE),
        );
        return proxy::proxy_define_own_property(vm, host, id, atom, &desc);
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
    if super::call_cold::is_user_private(vm, atom) {
        return super::call_cold::def_accessor(vm, id, atom, getter, setter);
    }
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
fn get_on_proto_chain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    let mut current = proto;
    while let Some(next) = get_on_object(vm, host, current, recv, atom)? {
        if let Some(value) = next.0 {
            return Ok(value);
        }
        let Some(parent) = next.1 else {
            break;
        };
        current = parent;
    }
    Ok(Value::UNDEFINED)
}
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
        if let Some(index) = atom_index(vm, atom)
            && index < vm.heap.strings.len(id)
        {
            return Ok(crate::builtins::object::str_idx(vm, id, index));
        }
        if let Some(proto) = vm.intrinsics.string_proto {
            return get_on_proto_chain(vm, host, proto, recv, atom);
        }
        return Ok(Value::UNDEFINED);
    }
    if recv.is_number() || recv.is_bool() || recv.is_bigint() {
        let proto = if recv.is_number() {
            vm.intrinsics.number_proto
        } else if recv.is_bool() {
            vm.intrinsics.boolean_proto
        } else {
            vm.intrinsics.bigint_proto
        };
        return match proto {
            Some(proto) => get_on_proto_chain(vm, host, proto, recv, atom),
            None => Ok(Value::UNDEFINED),
        };
    }
    if recv.is_symbol() {
        let symbol_atom = vm.atoms.intern("Symbol");
        let Some(binding) = vm.global_binding(symbol_atom) else {
            return Ok(Value::UNDEFINED);
        };
        let proto_atom = vm.atoms.intern("prototype");
        let proto = get_property(vm, host, binding.value, proto_atom)?;
        if let Some(proto_id) = proto.as_object() {
            return get_on_proto_chain(vm, host, proto_id, recv, atom);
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
        let value = host.host_get_prop(vm, header.host_handle(), recv, atom)?;
        return Ok(Some((Some(value), None)));
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        let value = proxy::proxy_get(vm, host, id, atom, recv)?;
        return Ok(Some((Some(value), None)));
    }
    let proto_closure = header.kind == ObjectKind::Closure && atom_text_is(vm, atom, "prototype");
    if proto_closure && !closure_has_prototype(vm, header) {
        return Ok(Some((None, header.proto)));
    }
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        let value = if typed_numeric_index_valid(vm, id, index) {
            typed_array_get(vm, id, index as u32).unwrap_or(Value::UNDEFINED)
        } else {
            Value::UNDEFINED
        };
        return Ok(Some((Some(value), None)));
    }
    if let Some(value) = dense_element(vm, header, atom) {
        return Ok(Some((Some(value), None)));
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        // Very long arrays keep their length only in the dictionary, and an element written
        // past the end updates only the elements, so the larger one is current.
        let dict = (header.shape == ShapeId::DICT).then_some(header.aux);
        let stored = dict
            .and_then(|raw| vm.heap.dicts.get_raw(raw)?.get(atom)?.value.as_f64())
            .unwrap_or(0.0);
        let length = f64::from(array_length(vm, id)).max(stored);
        return Ok(Some((Some(Value::from_number(length)), None)));
    }
    if header.shape == ShapeId::DICT {
        if let Some(value) = get_dict_property(vm, host, header.aux, recv, atom)? {
            return Ok(Some((Some(value), None)));
        }
    } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        let value = read_own_slot(vm, id, header, slot.offset);
        return Ok(Some((Some(value), None)));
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
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        let allowed = proxy::proxy_set(vm, host, id, atom, value, recv)?;
        if !allowed && strict {
            return Err(type_error("proxy set trap returned false"));
        }
        return Ok(true);
    }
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
        return if strict {
            Err(type_error("property is not writable"))
        } else {
            Ok(false)
        };
    }
    write_own_slot(vm, id, slot.offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(true)
}
#[rustfmt::skip]
fn set_on_host_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, (id, proto): (ObjectId, ObjectId), recv: Value, atom: Atom, value: Value, strict: bool) -> Result<Option<bool>, JsError> {
    let (handle, key) = (vm.heap.header(proto).host_handle(), atom_key_value(vm, atom));
    if let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? {
        if desc.get.is_some() || desc.set.is_some() {
            if let Some(setter) = desc.set.filter(|&s| is_callable(vm, s)) { vm.call_value(setter, recv, &[value], host)?; return Ok(Some(true)); }
            return if strict { Err(type_error("property has no setter")) } else { Ok(Some(true)) };
        }
        if !desc.writable.unwrap_or(true) {
            return if strict { Err(type_error("inherited property is not writable")) } else { Ok(Some(true)) };
        }
        return Ok(Some(false));
    }
    if vm.global_object == Some(id) && vm.heap.header(id).proto == Some(proto) {
        let ok = host.host_set_prop(vm, handle, Value::from_object(proto), atom, value)?;
        return if !ok && strict { Err(type_error("cannot set property on host object")) } else { Ok(Some(true)) };
    }
    Ok(None)
}
#[rustfmt::skip]
pub(super) fn set_on_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId, recv: Value, atom: Atom, value: Value, strict: bool) -> Result<bool, JsError> {
    let mut current = vm.heap.header(id).proto;
    while let Some(proto) = current {
        let header = vm.heap.header(proto);
        if header.kind == ObjectKind::Host {
            if let Some(handled) = set_on_host_proto(vm, host, (id, proto), recv, atom, value, strict)? { return Ok(handled); }
            current = host.host_get_proto(vm, header.host_handle())?;
            continue;
        }
        if is_proxy_object(header) {
            normalize_proxy(vm, proto, header);
            let allowed = proxy::proxy_set(vm, host, proto, atom, value, recv)?;
            if !allowed && strict { return Err(type_error("proxy set trap returned false")); }
            return Ok(true);
        }
        if header.kind == ObjectKind::TypedArray && is_integer_indexed(vm, proto) && let Some(index) = canonical_numeric_index(vm, atom) {
            return Ok(!typed_numeric_index_valid(vm, proto, index));
        }
        if header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux) && let Some(entry) = dict.get(atom).copied() {
                return invoke_proto_setter(vm, host, entry, recv, value, strict);
            }
        } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
            if !slot.flags.is_writable() && strict { return Err(type_error("inherited property is not writable")); }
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
fn current_frame_strict(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT))
}
fn throw_if_strict_delete_failed(vm: &Vm, result: bool) -> Result<bool, JsError> {
    if !result && current_frame_strict(vm) {
        return Err(type_error("Cannot delete property"));
    }
    Ok(result)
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
fn remove_dense_element(vm: &mut Vm, id: ObjectId, index: u32) -> Result<bool, JsError> {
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
    if let Some(kind) = vm.heap.elements.get_mut(elements_id) {
        delete_dense_element(kind, index);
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
fn delete_own_key(vm: &mut Vm, id: ObjectId, atom: Atom) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        return Ok(false);
    }
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        return Ok(!typed_numeric_index_valid(vm, id, index));
    }
    if named_own_configurable(vm, header, atom) == Some(false) {
        return Ok(false);
    }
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
        if let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux) {
            dict.remove(atom);
        }
    } else {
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
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}
fn delete_property_raw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    if value.is_nullish() {
        return Err(type_error("cannot delete a property of null or undefined"));
    }
    if let Some(text) = value.as_string() {
        let index = atom_index(vm, atom);
        let present = index.is_some_and(|i| i < vm.heap.strings.len(text));
        return Ok(!present && !atom_text_is(vm, atom, "length"));
    }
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
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        return proxy::proxy_delete_property(vm, host, id, atom);
    }
    delete_own_key(vm, id, atom)
}
/// Implements `[[Delete]]` for a string key, throwing in strict mode on failure.
pub fn delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    let result = delete_property_raw(vm, host, value, atom)?;
    throw_if_strict_delete_failed(vm, result)
}
/// Deletes an indexed element, returning the boolean delete result.
pub(crate) fn delete_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    let result = delete_index_raw(vm, host, target, key)?;
    throw_if_strict_delete_failed(vm, result)
}
fn delete_index_raw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    if target.is_nullish() {
        return Err(type_error("cannot delete a property of null or undefined"));
    }
    let index = super::property::index_of_key(vm, key);
    let (Some(id), Some(index)) = (target.as_object(), index) else {
        let atom = super::ops::value_to_atom(vm, host, key)?;
        return delete_property_raw(vm, host, target, atom);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_delete_prop(vm, header.host_handle(), key);
    }
    let atom = vm.atoms.intern(&index.to_string());
    delete_property_raw(vm, host, target, atom)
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
        return host_enumerable_keys(vm, host, header);
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        let candidates = proxy::proxy_own_keys(vm, host, id)?;
        let mut out = Vec::with_capacity(candidates.len());
        for key in candidates {
            vm.root_temp(key);
            if let Some(desc) = get_own_property_desc(vm, host, target, key)?
                && desc.enumerable.unwrap_or(false)
            {
                out.push(key);
            }
        }
        return Ok(out);
    }
    let mut keys: Vec<Value> = Vec::new();
    // Typed array elements live outside the element storage walked below, and an index past
    // a shrunken or detached buffer no longer names a property.
    let typed_length = typed_view(vm, id).map_or(0, |view| view.length);
    for index in 0..typed_length {
        if is_integer_indexed(vm, id) && typed_numeric_index_valid(vm, id, f64::from(index)) {
            let text = vm.heap.strings.intern_latin1(index.to_string().as_bytes());
            keys.push(Value::from_string(text));
        }
    }
    let element_length = array_length(vm, id);
    for index in 0..element_length {
        let Some(elements_id) = header.elements else {
            break;
        };
        if let Some(value) = vm.heap.elements.get_elem(elements_id, index)
            && !value.is_empty()
        {
            let text = index.to_string();
            let id = vm.heap.strings.intern_latin1(text.as_bytes());
            keys.push(Value::from_string(id));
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
#[rustfmt::skip]
fn host_enumerable_keys(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, header: ObjHeader) -> Result<Vec<Value>, JsError> {
    let handle = header.host_handle(); let all_keys = host.host_own_keys(vm, handle)?; let base = vm.enter_roots(); let mut out = Vec::new();
    for key in all_keys { if !key.is_string() { continue; } vm.root_temp(key); if let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? && desc.enumerable == Some(true) { out.push(key); } }
    vm.exit_roots(base); Ok(out)
}
#[rustfmt::skip]
fn closure_has_prototype(vm: &mut Vm, header: ObjHeader) -> bool {
    if header.flags & crate::builtins::FLAG_NON_CONSTRUCTIBLE != 0 { return false; }
    let Some(flags) = vm.heap.closures.get_raw(header.payload as u32).and_then(|data| data.chunk).and_then(|chunk| vm.chunks.get(chunk)).and_then(|entry| entry.as_resident()).map(|body| body.flags.0) else { return false; };
    const BOUND: u16 = 1 << 15; const NON_CTOR: u16 = crate::compiler::bytecode::ChunkFlags::ARROW | crate::compiler::bytecode::ChunkFlags::ASYNC | crate::compiler::bytecode::ChunkFlags::METHOD; const CTORS: u16 = crate::compiler::bytecode::ChunkFlags::CONSTRUCTOR | crate::compiler::bytecode::ChunkFlags::DERIVED_CTOR;
    flags & (BOUND | NON_CTOR) == 0 && (flags & CTORS == 0 || header.flags & crate::heap::FLAG_CTOR != 0)
}
#[rustfmt::skip]
fn materialize_function_prototype(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> Result<Value, JsError> {
    let base = vm.enter_roots(); let closure_value = Value::from_object(id); vm.root_temp(closure_value); let mut proto_header = ObjHeader::new(ObjectKind::Ordinary); proto_header.shape = ShapeId::EMPTY; proto_header.proto = vm.intrinsics.object_proto; proto_header.flags |= crate::heap::FLAG_IS_PROTO;
    let proto_id = vm.rooted_alloc_object(SlabClass::Class1, proto_header); let proto_value = Value::from_object(proto_id); vm.root_temp(proto_value);
    let outcome = (|| -> Result<(), JsError> { let constructor_atom = vm.atoms.intern("constructor"); define_data_property(vm, host, proto_id, constructor_atom, closure_value, PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE)?; let prototype_atom = vm.atoms.intern("prototype"); define_data_property(vm, host, id, prototype_atom, proto_value, PropertyFlags::WRITABLE)?; Ok(()) })(); vm.exit_roots(base); outcome.map(|()| proto_value)
}
#[rustfmt::skip]
fn synthetic_own_desc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId, header: ObjHeader, atom: Atom) -> Result<Option<PropDesc>, JsError> {
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") { let writable = header.flags & FLAG_FROZEN == 0; return Ok(Some(PropDesc::data(Value::from_f64(f64::from(array_length(vm, id))), writable, false, false))); }
    let (is_prototype, is_length, is_name) = (atom_text_is(vm, atom, "prototype"), atom_text_is(vm, atom, "length"), atom_text_is(vm, atom, "name"));
    if !(matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn) && (is_prototype || is_length || is_name)) { return Ok(None); }
    if is_prototype {
        let has_proto = if header.kind == ObjectKind::Closure { closure_has_prototype(vm, header) } else { header.flags & crate::heap::FLAG_CTOR != 0 && header.flags & crate::builtins::FLAG_NON_CONSTRUCTIBLE == 0 };
        if !has_proto { return Ok(None); }
        let proto_value = materialize_function_prototype(vm, host, id)?; return Ok(Some(PropDesc::data(proto_value, true, false, false)));
    }
    if header.kind == ObjectKind::Closure {
        let body = vm.heap.closures.get_raw(header.payload as u32).and_then(|data| data.chunk).and_then(|chunk| vm.chunks.get(chunk)).and_then(|entry| entry.as_resident());
        if is_length { return Ok(Some(PropDesc::data(Value::from_i32(i32::from(body.map_or(0, |body| body.param_count))), false, false, true))); } let name = body.and_then(|body| vm.atoms.resolve(body.name)).unwrap_or("").to_owned(); return Ok(Some(PropDesc::data(Value::from_string(vm.heap.strings.intern_str(&name)), false, false, true)));
    }
    if is_length { return Ok(Some(PropDesc::data(Value::from_i32(0), false, false, true))); } let name = vm.natives.get(header.aux_u32 as usize).and_then(|native| vm.atoms.resolve(native.name)).unwrap_or("").to_owned();
    Ok(Some(PropDesc::data(Value::from_string(vm.heap.strings.intern_str(&name)), false, false, true)))
}
/// Reads an own property descriptor as a `PropDesc` for internal callers.
#[rustfmt::skip]
pub fn get_own_property_desc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, key: Value) -> Result<Option<PropDesc>, JsError> {
    let Some(id) = target.as_object() else { return Ok(None); }; let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let base = vm.enter_roots(); vm.root_temp(key); let result = host.host_get_own_prop_desc(vm, header.host_handle(), key); vm.exit_roots(base); return result;
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header); let atom = if let Ok(atom) = super::ops::value_to_atom(vm, host, key) { atom } else { return Ok(None); }; return proxy::proxy_get_own_property_descriptor(vm, host, id, atom);
    }
    let atom = super::ops::value_to_atom(vm, host, key)?;
    if header.kind == ObjectKind::Closure && atom_text_is(vm, atom, "prototype") && !closure_has_prototype(vm, header) { return Ok(None); }
    if let Some(value) = dense_element(vm, header, atom) { let flags = element_flags(header); return Ok(Some(PropDesc::data(value, flags.is_writable(), flags.contains(PropertyFlags::ENUMERABLE), flags.contains(PropertyFlags::CONFIGURABLE)))); }
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux) && let Some(entry) = dict.get(atom) {
            let flags = entry.flags;
            if flags.is_accessor() { return Ok(Some(PropDesc::accessor(entry.value, entry.setter, flags.contains(PropertyFlags::ENUMERABLE), flags.contains(PropertyFlags::CONFIGURABLE)))); }
            return Ok(Some(PropDesc::data(entry.value, flags.is_writable(), flags.contains(PropertyFlags::ENUMERABLE), flags.contains(PropertyFlags::CONFIGURABLE))));
        } return synthetic_own_desc(vm, host, id, header, atom);
    }
    if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) { let value = read_own_slot(vm, id, header, slot.offset); return Ok(Some(PropDesc::data(value, slot.flags.is_writable(), slot.flags.contains(PropertyFlags::ENUMERABLE), slot.flags.contains(PropertyFlags::CONFIGURABLE)))); }
    synthetic_own_desc(vm, host, id, header, atom)
}
/// Builds an iterator result object `{ value, done }`.
pub(crate) fn make_iter_result(vm: &mut Vm, value: Value, done: bool) -> Result<Value, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    header.proto = vm.intrinsics.object_proto;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    let result = Value::from_object(id);
    vm.root_temp(result);
    let dict_id = vm.heap.alloc_dict(DictObject::new());
    let value_atom = vm.atoms.intern("value");
    let done_atom = vm.atoms.intern("done");
    if let Some(dict) = vm.heap.dicts.get_raw_mut(dict_id.raw()) {
        dict.insert(value_atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED);
        let flag = if done { Value::TRUE } else { Value::FALSE };
        dict.insert(done_atom, PropertyFlags::DEFAULT, flag, Value::UNDEFINED);
    }
    let mut patched = vm.heap.header(id);
    patched.shape = ShapeId::DICT;
    patched.aux = dict_id.raw();
    vm.heap.set_header(id, &patched);
    vm.exit_roots(base);
    Ok(result)
}
/// Implements the `in` operator with dense elements and proxy support.
pub(crate) fn has_property_full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    if super::call_cold::is_user_private(vm, atom) {
        return super::call_cold::has_private(vm, value, atom);
    }
    let Some(mut current) = value.as_object() else {
        if value.is_string() && atom_text_is(vm, atom, "length") {
            return Ok(true);
        }
        return Ok(false);
    };
    loop {
        let header = vm.heap.header(current);
        if header.kind == ObjectKind::Host {
            let base = vm.enter_roots();
            let key = atom_key_value(vm, atom);
            vm.root_temp(key);
            let result = host.host_has_prop(vm, header.host_handle(), key);
            vm.exit_roots(base);
            return result;
        }
        if is_proxy_object(header) {
            normalize_proxy(vm, current, header);
            return proxy::proxy_has(vm, host, current, atom);
        }
        if header.kind == ObjectKind::TypedArray
            && is_integer_indexed(vm, current)
            && let Some(index) = canonical_numeric_index(vm, atom)
        {
            return Ok(typed_numeric_index_valid(vm, current, index));
        }
        if let Some(elements) = header.elements
            && let Some(index) = atom_index(vm, atom)
            && let Some(element) = vm.heap.elements.get_elem(elements, index)
            && !element.is_empty()
        {
            return Ok(true);
        }
        let mut hidden_prototype = header.kind == ObjectKind::Closure;
        if hidden_prototype {
            hidden_prototype =
                atom_text_is(vm, atom, "prototype") && !closure_has_prototype(vm, header);
        }
        if !hidden_prototype {
            if header.shape == ShapeId::DICT {
                if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                    && dict.contains_key(atom)
                {
                    return Ok(true);
                }
            } else if vm.heap.shapes.lookup(header.shape, atom).is_some() {
                return Ok(true);
            }
        }
        if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
            return Ok(true);
        }
        let Some(proto) = header.proto else {
            break;
        };
        current = proto;
    }
    Ok(false)
}
