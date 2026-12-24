// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Cold ordinary-object dictionary, definition, and key-enumeration helpers.
use crate::atom::Atom;
use crate::builtins::function_legacy::restricted_get;
use crate::builtins::{boxed_string, proxy};
use crate::error::JsError;
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjectKind, ObjHeader};
use crate::host::{HostHooks, PropDesc};
use crate::shape::{DictEntry, DictObject, PropertyFlags};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use super::Vm;
use super::property_errors;
use super::property::{
    MISSING, array_length, atom_key_value, bump_proto_if_needed, current_array_length,
    canonical_numeric_index, find_hidden, is_callable, is_integer_indexed, own_private,
    read_own_slot, shape_has_prop, type_error, typed_array_get_with_host,
    typed_numeric_index_valid, typed_view, write_own_slot,
};
#[optimize(size)]
pub(crate) fn is_proxy_object(header: ObjHeader) -> bool {
    header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY
}
#[optimize(size)]
pub(crate) fn normalize_proxy(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> ObjHeader {
    if header.shape != ShapeId::PROXY {
        return header;
    }
    // Lower the sentinel shape so writes reach proxy routing in try_set_own.
    let mut next = header;
    next.shape = ShapeId::EMPTY;
    vm.heap.set_header(id, &next);
    next
}
#[optimize(size)]
pub(crate) fn atom_index(vm: &Vm, atom: Atom) -> Option<u32> {
    crate::builtins::object::parse_index_string(vm.atoms.resolve(atom)?)
}
#[optimize(size)]
pub(crate) fn element_flags(header: ObjHeader) -> PropertyFlags {
    let mut flags = PropertyFlags::ENUMERABLE;
    if header.flags & FLAG_FROZEN == 0 {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    if header.flags & (FLAG_FROZEN | FLAG_SEALED) == 0 {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    flags
}
#[optimize(size)]
fn element_at(vm: &Vm, elements: ElementsId, index: u32) -> Option<Value> {
    let value = vm.heap.elements.get_elem(elements, index)?;
    (!value.is_empty()).then_some(value)
}
#[optimize(size)]
fn dense_element(vm: &Vm, header: ObjHeader, atom: Atom) -> Option<Value> {
    let index = atom_index(vm, atom)?;
    element_at(vm, header.elements?, index)
}
#[optimize(size)]
fn dict_get(vm: &Vm, raw: u32, atom: Atom) -> Option<DictEntry> {
    vm.heap.dicts.get_raw(raw)?.get(atom).copied()
}
#[optimize(size)]
fn dict_remove(vm: &mut Vm, raw: u32, atom: Atom) -> Option<DictEntry> {
    let removed = vm
        .heap
        .dicts
        .get_raw_mut(raw)
        .and_then(|mut dict| dict.remove(atom))?;
    if removed.flags.is_accessor() {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    Some(removed)
}
#[optimize(size)]
fn typed_index(vm: &Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Option<f64> {
    if header.kind != ObjectKind::TypedArray || !is_integer_indexed(vm, id) {
        return None;
    }
    canonical_numeric_index(vm, atom)
}
#[optimize(size)]
fn typed_index_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    index: f64,
) -> Option<Value> {
    if !typed_numeric_index_valid(vm, host, id, index) {
        return None;
    }
    typed_array_get_with_host(vm, host, id, index as u32)
}
#[optimize(size)]
fn mapped_argument(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
) -> Option<(u32, PropertyFlags, Value)> {
    if header.kind != ObjectKind::Arguments {
        return None;
    }
    let index = atom_index(vm, atom)?;
    let (flags, value) = super::arguments::mapped_props(vm, id, index)?;
    Some((index, flags, value))
}
#[optimize(size)]
fn update_slot_value(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    offset: u16,
    value: Value,
) -> Result<(), JsError> {
    if read_own_slot(vm, id, header, offset).to_bits() == value.to_bits() {
        return Ok(());
    }
    write_own_slot(vm, id, offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(())
}
#[optimize(size)]
fn refuse_write(strict: bool, vm: &mut Vm, recv: Value, atom: Atom) -> Result<bool, JsError> {
    if strict {
        return Err(property_errors::read_only(vm, recv, atom));
    }
    Ok(false)
}
#[optimize(size)]
fn rooted_atom_key(vm: &mut Vm, atom: Atom) -> (usize, Value) {
    let base = vm.enter_roots();
    let key = atom_key_value(vm, atom);
    vm.root_temp(key);
    (base, key)
}
type ShapeProps = smallvec::SmallVec<[(Atom, u16, PropertyFlags); 16]>;
#[optimize(size)]
pub(crate) fn shape_props(vm: &Vm, shape: ShapeId) -> ShapeProps {
    let mut entries = ShapeProps::new();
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
#[optimize(size)]
pub(super) fn get_hidden_private(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    let by_recv = (!recv.is_empty())
        .then(|| recv.as_object().and_then(|id| find_hidden(vm, id, atom)))
        .flatten();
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
#[optimize(size)]
pub(super) fn private_dict_mut(
    vm: &mut Vm,
    id: ObjectId,
) -> Result<crate::heap::ArenaMut<'_, DictObject>, JsError> {
    let raw = ensure_dict(vm, id)?;
    vm.heap
        .dicts
        .get_raw_mut(raw)
        .ok_or_else(|| type_error("invalid dict"))
}
/// Inserts or updates an internal hidden slot, ignoring extensibility and integrity flags.
#[optimize(size)]
pub(crate) fn define_hidden_slot(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    value: Value,
) -> Result<(), JsError> {
    private_dict_mut(vm, id)?.insert(atom, PropertyFlags::WRITABLE, value, Value::UNDEFINED);
    bump_proto_if_needed(vm, id);
    Ok(())
}
/// Drops an own property regardless of configurability, for builtin installation repairs.
#[optimize(size)]
pub(crate) fn forget_own_property(vm: &mut Vm, id: ObjectId, atom: Atom) -> bool {
    if vm.heap.header(id).shape != ShapeId::DICT {
        let _ = convert_to_dict(vm, id);
    }
    let raw = vm.heap.header(id).aux;
    let removed = dict_remove(vm, raw, atom);
    if removed.is_some() {
        bump_proto_if_needed(vm, id);
    }
    removed.is_some()
}
#[optimize(size)]
pub(super) fn convert_to_dict(vm: &mut Vm, id: ObjectId) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        return Ok(());
    }
    let props = shape_props(vm, header.shape);
    // An object that starts out as a dictionary would otherwise allocate for its first property
    // and again for the second.
    let mut dict = DictObject::with_capacity((props.len() + 1).max(4));
    for (atom, offset, flags) in props {
        let value = read_own_slot(vm, id, header, offset);
        dict.append(atom, flags, value);
    }
    if let Some(buffer) = vm.heap.overflow_of(&header) {
        vm.heap.free_overflow(buffer);
    }
    if header.kind == ObjectKind::Array {
        let length_atom = Atom::LENGTH;
        if !dict.contains_key(length_atom) {
            let len = header.elements.map_or(0, |e| vm.heap.elements.len(e));
            let val = Value::from_number(f64::from(len));
            dict.insert(length_atom, PropertyFlags::WRITABLE, val, Value::UNDEFINED);
        }
    }
    let dict_id = vm.heap.alloc_dict(dict);
    vm.heap.clear_inline_slots(id);
    let mut next = header;
    next.shape = ShapeId::DICT;
    next.aux = dict_id.raw();
    vm.heap.set_header(id, &next);
    Ok(())
}
#[optimize(size)]
pub(crate) fn ensure_dict(vm: &mut Vm, id: ObjectId) -> Result<u32, JsError> {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT {
        convert_to_dict(vm, id)?;
    }
    Ok(vm.heap.header(id).aux)
}
/// Defines an own data property with explicit attributes.
#[optimize(size)]
pub(crate) fn define_data_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    flags: PropertyFlags,
) -> Result<bool, JsError> {
    if super::call_cold::is_user_private(vm, atom) {
        return super::private_members::def_private(vm, id, atom, value, flags);
    }
    let header = vm.heap.header(id);
    let desc = data_desc(value, flags);
    if header.kind == ObjectKind::Host {
        let (base, key) = rooted_atom_key(vm, atom);
        let result = host.host_define_own_prop(vm, header.host_handle(), key, desc);
        vm.exit_roots(base);
        return result;
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        return proxy::proxy_define_own_property(vm, host, id, atom, &desc);
    }
    let existing = header.shape != ShapeId::DICT && shape_has_prop(vm, header.shape, atom);
    if existing && flags == PropertyFlags::DEFAULT {
        return update_existing_slot(vm, id, header, atom, value, flags);
    }
    if header.shape == ShapeId::DICT || flags.is_accessor() || existing {
        return dict_define(vm, id, atom, flags, value, Value::UNDEFINED);
    }
    if header.flags & FLAG_EXTENSIBLE == 0 {
        return Ok(false);
    }
    super::property::add_property(vm, id, atom, flags, value)?;
    Ok(true)
}
/// Defines or merges an own accessor property, storing it in dictionary storage.
#[optimize(size)]
pub(crate) fn define_accessor_property(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    getter: Value,
    setter: Value,
) -> Result<bool, JsError> {
    if super::call_cold::is_user_private(vm, atom) {
        return super::private_members::def_accessor(vm, id, atom, getter, setter);
    }
    let raw = ensure_dict(vm, id)?;
    let (mut get, mut set) = (getter, setter);
    if let Some(entry) = dict_get(vm, raw, atom)
        && entry.flags.is_accessor()
    {
        if get.is_undefined() {
            get = entry.value;
        }
        if set.is_undefined() {
            set = entry.setter;
        }
    }
    let flags = PropertyFlags::DEFAULT.union(PropertyFlags::ACCESSOR);
    dict_define(vm, id, atom, flags, get, set)
}
#[optimize(size)]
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
    let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else {
        return Err(type_error("invalid dictionary object"));
    };
    let replaced = dict.insert(atom, flags, value, setter);
    drop(dict);
    if replaced.is_some_and(|old| old.flags.is_accessor()) {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}
#[optimize(size)]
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
    update_slot_value(vm, id, header, slot.offset, value)?;
    Ok(true)
}
#[optimize(size)]
fn get_dict_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dict_raw: u32,
    recv: Value,
    atom: Atom,
) -> Result<Option<Value>, JsError> {
    let Some(entry) = dict_get(vm, dict_raw, atom) else {
        return Ok(None);
    };
    if !entry.flags.is_accessor() {
        return Ok(Some(entry.value));
    }
    let getter = entry.value;
    if let Some(value) = restricted_get(vm, host, recv, atom, getter, entry.setter)? {
        return Ok(Some(value));
    }
    if is_callable(vm, getter) {
        return Ok(Some(vm.call_value(getter, recv, &[], host)?));
    }
    Ok(Some(Value::UNDEFINED))
}
pub(super) type GetStep = Option<(Option<Value>, Option<ObjectId>)>;
#[optimize(size)]
fn found(value: Value) -> Result<GetStep, JsError> {
    Ok(Some((Some(value), None)))
}
#[optimize(size)]
pub(crate) fn get_on_chain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    start: ObjectId,
    recv: Value,
    atom: Atom,
    typed_length: bool,
) -> Result<Value, JsError> {
    let mut current = start;
    while let Some(next) = get_on_object_with(vm, host, current, recv, atom, typed_length)? {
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
#[optimize(size)]
pub(super) fn get_primitive_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    if let Some(id) = recv.as_string() {
        if atom == Atom::LENGTH {
            return Ok(Value::from_i32(vm.heap.strings.len(id) as i32));
        }
        if let Some(index) = atom_index(vm, atom)
            && index < vm.heap.strings.len(id)
        {
            return Ok(crate::builtins::object::str_idx(vm, id, index));
        }
    }
    match super::inherited_set::primitive_proto(vm, recv)? {
        Some(proto) => get_on_chain(vm, host, proto, recv, atom, true),
        None => Ok(Value::UNDEFINED),
    }
}

#[optimize(size)]
pub(super) fn get_on_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
) -> Result<GetStep, JsError> {
    get_on_object_with(vm, host, id, recv, atom, true)
}

#[optimize(size)]
fn get_on_object_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
    typed_length: bool,
) -> Result<GetStep, JsError> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return found(host.host_get_prop(vm, header.host_handle(), recv, atom)?);
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        return found(proxy::proxy_get(vm, host, id, atom, recv)?);
    }
    // Reading is the one thing that works without properties: scripts go through the characters
    // of a boxed string, but hardly ever list or change them.
    if header.kind == ObjectKind::BoxedString
        && let Some(index) = atom_index(vm, atom)
    {
        let unit = boxed_string::character(vm, id, index);
        return Ok(Some((unit, header.proto)));
    }
    let header = super::observe_closure_meta(vm, id, header, atom);
    if let Some(index) = typed_index(vm, id, header, atom) {
        return found(typed_index_value(vm, host, id, index).unwrap_or(Value::UNDEFINED));
    }
    if let Some((_, _, value)) = mapped_argument(vm, id, header, atom) {
        return found(value);
    }
    if let Some(value) = dense_element(vm, header, atom) {
        return found(value);
    }
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return found(current_array_length(vm, id, header, atom));
    }
    if header.shape == ShapeId::DICT {
        if let Some(value) = get_dict_property(vm, host, header.aux, recv, atom)? {
            return found(value);
        }
    } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        return found(read_own_slot(vm, id, header, slot.offset));
    }
    if typed_length
        && recv.as_object() == Some(id)
        && header.kind == ObjectKind::TypedArray
        && atom == Atom::LENGTH
        && is_integer_indexed(vm, id)
        && super::ic::typed_length_fill(vm, id)
    {
        crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
        let length = typed_view(vm, id).map_or(0, |view| view.length);
        return found(Value::from_number(f64::from(length)));
    }
    Ok(Some((None, header.proto)))
}
#[optimize(size)]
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
        if !proxy::proxy_set(vm, host, id, atom, value, recv)? && strict {
            return Err(property_errors::refused_by_proxy(vm, "set", atom));
        }
        return Ok(true);
    }
    if header.kind == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && super::arguments::write_mapped(vm, id, index, value)
    {
        return Ok(true);
    }
    if header.shape == ShapeId::DICT {
        let Some(entry) = dict_get(vm, header.aux, atom) else {
            return Ok(false);
        };
        if entry.flags.is_accessor() {
            if is_callable(vm, entry.setter) {
                vm.call_value(entry.setter, recv, &[value], host)?;
            } else if strict {
                return Err(property_errors::read_only(vm, recv, atom));
            }
            return Ok(true);
        }
        if !entry.flags.is_writable() {
            return refuse_write(strict, vm, recv, atom);
        }
        if entry.value.to_bits() == value.to_bits() {
            return Ok(true);
        }
        let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux) else {
            return Ok(false);
        };
        if let Some(entry) = dict.get_mut(atom) {
            entry.value = value;
            drop(dict);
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
        return refuse_write(strict, vm, recv, atom);
    }
    update_slot_value(vm, id, header, slot.offset, value)?;
    Ok(true)
}
#[optimize(size)]
fn current_frame_strict(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT))
}
#[optimize(size)]
fn delete_dense_element(kind: &mut ElementsKind, index: u32) {
    match kind {
        ElementsKind::Sparse(map) => {
            map.remove(&index);
        }
        ElementsKind::Empty => {}
        _ => {
            kind.promote_to_values();
            if let ElementsKind::PackedValues(values) = kind
                && let Some(slot) = values.get_mut(index as usize)
            {
                *slot = Value::EMPTY;
            }
        }
    }
}
#[optimize(size)]
pub(super) fn remove_dense_element(vm: &mut Vm, id: ObjectId, index: u32) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    let Some(elements_id) = header.elements else {
        return Ok(true);
    };
    if element_at(vm, elements_id, index).is_none() {
        return Ok(true);
    }
    if !element_flags(header).contains(PropertyFlags::CONFIGURABLE) {
        return Ok(false);
    }
    if let Some(mut kind) = vm.heap.elements.get_mut(elements_id) {
        delete_dense_element(&mut kind, index);
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}
#[optimize(size)]
fn named_own_configurable(vm: &Vm, header: ObjHeader, atom: Atom) -> Option<bool> {
    if header.shape == ShapeId::DICT {
        let entry = dict_get(vm, header.aux, atom)?;
        return Some(entry.flags.contains(PropertyFlags::CONFIGURABLE));
    }
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    Some(slot.flags.contains(PropertyFlags::CONFIGURABLE))
}
#[optimize(size)]
fn delete_own_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Result<bool, JsError> {
    let header = super::observe_closure_meta(vm, id, vm.heap.header(id), atom);
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return Ok(false);
    }
    if let Some(index) = typed_index(vm, id, header, atom) {
        return Ok(!typed_numeric_index_valid(vm, host, id, index));
    }
    if let Some((index, flags, _)) = mapped_argument(vm, id, header, atom) {
        if !flags.contains(PropertyFlags::CONFIGURABLE) {
            return Ok(false);
        }
        super::arguments::clear_mapping(vm, id, index);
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
        dict_remove(vm, header.aux, atom);
    } else {
        let new_shape = vm.heap.shapes.delete_property(header.shape, atom);
        if new_shape == ShapeId::DICT {
            let raw = ensure_dict(vm, id)?;
            dict_remove(vm, raw, atom);
        } else {
            // The place stays, and the collector reads all places. Without this the value would
            // live for as long as the object does.
            if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
                write_own_slot(vm, id, slot.offset, Value::UNDEFINED)?;
            }
            vm.heap.set_shape(id, new_shape);
        }
    }
    bump_proto_if_needed(vm, id);
    Ok(true)
}
#[optimize(size)]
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
    if let Some(deleted) = super::plain_object::delete(vm, id, atom, false) {
        return Ok(deleted);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let (base, key) = rooted_atom_key(vm, atom);
        let result = host.host_delete_prop(vm, header.host_handle(), key);
        vm.exit_roots(base);
        return result;
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        return proxy::proxy_delete_property(vm, host, id, atom);
    }
    delete_own_key(vm, host, id, atom)
}
/// Implements `[[Delete]]` for a string key, throwing in strict mode on failure.
#[optimize(size)]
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
    if let Some(id) = vm
        .global_object
        .filter(|&id| result && value.as_object() == Some(id))
    {
        super::sync_global_definition(vm, id, atom);
    }
    Ok(result)
}
/// Deletes an indexed element, returning the boolean delete result.
#[optimize(size)]
pub(crate) fn delete_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    if super::keyed::delete(vm, target, key) {
        return Ok(true);
    }
    // The error needs the key as well, and a page must not see its conversion twice.
    let key = if key.is_object() && !target.is_nullish() {
        let atom = super::ops::value_to_atom(vm, host, key)?;
        super::property::atom_key_value(vm, atom)
    } else {
        key
    };
    let result = delete_index_raw(vm, host, target, key)?;
    if !result && current_frame_strict(vm) {
        let atom = super::ops::value_to_atom(vm, host, key)?;
        return Err(property_errors::not_deletable(vm, target, atom));
    }
    Ok(result)
}
#[optimize(size)]
fn delete_index_raw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    if target.is_nullish() {
        return Err(type_error("Cannot convert undefined or null to object"));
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
    let atom = vm.atoms.intern_u32(index);
    delete_property_raw(vm, host, target, atom)
}
/// Enumerates own enumerable string keys in spec order (dense indices, then names).
#[optimize(size)]
pub fn own_enumerable_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<Vec<Value>, JsError> {
    crate::builtins::object::own_enumerable_keys(vm, host, target)
}
#[optimize(size)]
#[rustfmt::skip]
pub(super) fn closure_has_prototype(vm: &Vm, header: ObjHeader) -> bool {
    if header.flags & crate::builtins::FLAG_NON_CONSTRUCTIBLE != 0 { return false; }
    let Some(flags) = vm.heap.closures.get_raw(header.payload as u32).and_then(|data| data.chunk).and_then(|chunk| vm.chunks.get(chunk)).and_then(|entry| entry.flags()).map(|flags| flags.0) else { return false; };
    const BOUND: u16 = 1 << 15; const ARROW: u16 = crate::compiler::bytecode::ChunkFlags::ARROW; const GENERATOR: u16 = crate::compiler::bytecode::ChunkFlags::GENERATOR; const NON_CTOR: u16 = ARROW | crate::compiler::bytecode::ChunkFlags::ASYNC | crate::compiler::bytecode::ChunkFlags::METHOD; const CTORS: u16 = crate::compiler::bytecode::ChunkFlags::CONSTRUCTOR | crate::compiler::bytecode::ChunkFlags::DERIVED_CTOR;
    if flags & BOUND != 0 { return false; }
    if flags & GENERATOR != 0 { return true; }
    flags & NON_CTOR == 0 && (flags & CTORS == 0 || header.flags & crate::heap::FLAG_CTOR != 0)
}
#[optimize(size)]
fn regexp_last_index(vm: &Vm, atom: Atom) -> bool {
    !atom.is_symbol()
        && vm
            .atoms
            .resolve(atom)
            .is_some_and(|text| text == "lastIndex")
}
#[optimize(size)]
fn synthetic_own_desc(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
) -> Option<PropDesc> {
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        let writable = header.flags & FLAG_FROZEN == 0;
        let length = Value::from_f64(f64::from(array_length(vm, id)));
        return Some(PropDesc::data(length, writable, false, false));
    }
    if header.kind == ObjectKind::RegExp && regexp_last_index(vm, atom) {
        return Some(data_desc(Value::from_i32(0), PropertyFlags::WRITABLE));
    }
    None
}
/// Reads an own property descriptor as a `PropDesc` for internal callers.
#[optimize(size)]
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
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        let Ok(atom) = super::ops::value_to_atom(vm, host, key) else {
            return Ok(None);
        };
        return proxy::proxy_get_own_property_descriptor(vm, host, id, atom);
    }
    let atom = super::ops::value_to_atom(vm, host, key)?;
    own_descriptor_atom(vm, host, id, atom)
}
#[optimize(size)]
fn data_desc(value: Value, flags: PropertyFlags) -> PropDesc {
    PropDesc::data(
        value,
        flags.is_writable(),
        flags.contains(PropertyFlags::ENUMERABLE),
        flags.contains(PropertyFlags::CONFIGURABLE),
    )
}
/// Reads an own descriptor of a non-proxy, non-host object at an atom key.
#[optimize(size)]
pub(crate) fn own_descriptor_atom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Result<Option<PropDesc>, JsError> {
    let header = vm.heap.header(id);
    let header = super::observe_closure_meta(vm, id, header, atom);
    if let Some(index) = typed_index(vm, id, header, atom) {
        let value = typed_index_value(vm, host, id, index);
        return Ok(value.map(|value| data_desc(value, PropertyFlags::DEFAULT)));
    }
    if let Some((_, flags, value)) = mapped_argument(vm, id, header, atom) {
        return Ok(Some(data_desc(value, flags)));
    }
    if let Some(value) = dense_element(vm, header, atom) {
        return Ok(Some(data_desc(value, element_flags(header))));
    }
    if header.shape == ShapeId::DICT {
        if let Some(entry) = dict_get(vm, header.aux, atom) {
            let flags = entry.flags;
            if flags.is_accessor() {
                return Ok(Some(PropDesc::accessor(
                    entry.value,
                    entry.setter,
                    flags.contains(PropertyFlags::ENUMERABLE),
                    flags.contains(PropertyFlags::CONFIGURABLE),
                )));
            }
            let value = if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
                current_array_length(vm, id, header, atom)
            } else {
                entry.value
            };
            return Ok(Some(data_desc(value, flags)));
        }
        return Ok(synthetic_own_desc(vm, id, header, atom));
    }
    if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        return Ok(Some(data_desc(
            read_own_slot(vm, id, header, slot.offset),
            slot.flags,
        )));
    }
    Ok(synthetic_own_desc(vm, id, header, atom))
}
/// Implements the `in` operator with dense elements and proxy support.
#[optimize(size)]
pub(crate) fn has_property_full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    if super::call_cold::is_user_private(vm, atom) {
        return super::private_members::has_private(vm, value, atom);
    }
    let Some(mut current) = value.as_object() else {
        return Ok(value.is_string() && atom == Atom::LENGTH);
    };
    loop {
        let header = vm.heap.header(current);
        if header.kind == ObjectKind::Host {
            let (base, key) = rooted_atom_key(vm, atom);
            let result = host.host_has_prop(vm, header.host_handle(), key);
            vm.exit_roots(base);
            return result;
        }
        if is_proxy_object(header) {
            normalize_proxy(vm, current, header);
            return proxy::proxy_has(vm, host, current, atom);
        }
        if let Some(index) = typed_index(vm, current, header, atom) {
            return Ok(typed_numeric_index_valid(vm, host, current, index));
        }
        if own_descriptor_atom(vm, host, current, atom)?.is_some() {
            return Ok(true);
        }
        let Some(proto) = vm.heap.header(current).proto else {
            break;
        };
        current = proto;
    }
    Ok(false)
}
#[cfg(test)]
#[path = "property_key_tests.rs"]
mod property_key_tests;
