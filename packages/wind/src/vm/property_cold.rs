// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Cold ordinary-object dictionary, definition, and key-enumeration helpers.
use crate::atom::Atom;
use crate::builtins::{boxed_string, proxy};
use crate::error::JsError;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjectKind, ObjHeader};
use crate::host::{HostHooks, PropDesc};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, Value};
use super::Vm;
use super::property_errors;
use super::property::{
    MISSING, array_length, atom_key_value, bump_proto_if_needed, current_array_length,
    canonical_numeric_index, find_hidden, is_callable, is_integer_indexed, own_private,
    read_own_slot, read_shaped_accessor, shape_has_prop, type_error, typed_array_get_with_host,
    typed_numeric_index_valid, typed_view, write_own_slot,
};
pub(crate) fn is_proxy_object(header: ObjHeader) -> bool {
    header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY
}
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
pub(crate) fn atom_index(vm: &Vm, atom: Atom) -> Option<u32> {
    crate::builtins::object::parse_index_string(vm.atoms.resolve(atom)?)
}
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
fn dense_element(vm: &Vm, header: ObjHeader, atom: Atom) -> Option<Value> {
    let elements = header.elements?;
    let index = atom_index(vm, atom)?;
    let value = vm.heap.elements.get_elem(elements, index)?;
    (!value.is_empty()).then_some(value)
}
type ShapeProps = smallvec::SmallVec<[(Atom, u16, PropertyFlags); 16]>;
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
// Built-in -> property lookup -> accessor -> run_u32 spans ~10 Wasm frames per cycle, so charge
// three stack-guard units (1.5 KiB), matching proxy traps, to stop before V8's native stack.
pub(super) const ACCESSOR_STACK_WEIGHT: u32 = 3;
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
        let proto = super::call::fast_prototype(vm, frame.closure(), vm.atom_prototype)??;
        own_private(vm, proto, atom).map(|_| proto)
    });
    let Some(owner) = owner else {
        return Ok(Value::UNDEFINED);
    };
    let (flags, value, _) = own_private(vm, owner, atom).unwrap_or(MISSING);
    if flags.is_accessor() && is_callable(vm, value) {
        return vm.call_value_weighted(value, recv, &[], host, ACCESSOR_STACK_WEIGHT);
    }
    Ok(value)
}
pub(super) fn private_dict_mut(
    vm: &mut Vm,
    id: ObjectId,
) -> Result<crate::heap::ArenaMut<'_, DictObject>, JsError> {
    convert_to_dict(vm, id)?;
    let raw = vm.heap.header(id).aux;
    vm.heap
        .dicts
        .get_raw_mut(raw)
        .ok_or_else(|| type_error("invalid dict"))
}
/// Inserts or updates an internal hidden slot, ignoring extensibility and integrity flags.
pub(crate) fn define_hidden_slot(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    value: Value,
) -> Result<(), JsError> {
    if super::property::store_in_shape(
        vm,
        id,
        atom,
        PropertyFlags::WRITABLE,
        value,
        Value::UNDEFINED,
    ) {
        return Ok(());
    }
    private_dict_mut(vm, id)?.insert(atom, PropertyFlags::WRITABLE, value, Value::UNDEFINED);
    bump_proto_if_needed(vm, id);
    Ok(())
}
/// Drops an own property regardless of configurability, for builtin installation repairs.
pub(crate) fn forget_own_property(vm: &mut Vm, id: ObjectId, atom: Atom) -> bool {
    if vm.heap.header(id).shape != ShapeId::DICT {
        let _ = convert_to_dict(vm, id);
    }
    let raw = vm.heap.header(id).aux;
    let removed = vm
        .heap
        .dicts
        .get_raw_mut(raw)
        .and_then(|mut dict| dict.remove(atom));
    if let Some(old) = removed {
        if old.flags.is_accessor() {
            vm.heap.shapes.bump_own_accessor_epoch();
        }
        bump_proto_if_needed(vm, id);
    }
    removed.is_some()
}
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
        let raw = read_own_slot(vm, id, header, offset);
        if flags.is_accessor() {
            let (get, set) = read_shaped_accessor(vm, flags, raw);
            dict.insert(atom, flags.without_accessor_pair(), get, set);
        } else {
            dict.append(atom, flags, raw);
        }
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
pub(crate) fn ensure_dict(vm: &mut Vm, id: ObjectId) -> Result<u32, JsError> {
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
        return super::private_members::def_private(vm, id, atom, value, flags);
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
    super::property::add_property(vm, id, atom, flags, value)?;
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
        return super::private_members::def_accessor(vm, id, atom, getter, setter);
    }
    let header = vm.heap.header(id);
    if !matches!(header.shape, ShapeId::DICT | ShapeId::PROXY) {
        let (merged_get, merged_set) = match vm.heap.shapes.lookup(header.shape, atom) {
            Some(slot) if slot.flags.is_accessor() => {
                let raw = read_own_slot(vm, id, header, slot.offset);
                let (old_get, old_set) = read_shaped_accessor(vm, slot.flags, raw);
                (
                    if getter.is_undefined() {
                        old_get
                    } else {
                        getter
                    },
                    if setter.is_undefined() {
                        old_set
                    } else {
                        setter
                    },
                )
            }
            _ => (getter, setter),
        };
        let flags = PropertyFlags::ENUMERABLE
            .union(PropertyFlags::CONFIGURABLE)
            .union(PropertyFlags::ACCESSOR);
        if crate::builtins::object::store_accessor_in_shape(
            vm, id, atom, flags, merged_get, merged_set,
        ) {
            return Ok(true);
        }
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
            .map_or(flags, |slot| slot.flags.without_accessor_pair());
        if !existing_flags.contains(PropertyFlags::CONFIGURABLE) && flags != existing_flags {
            return Ok(false);
        }
    }
    let raw = ensure_dict(vm, id)?;
    let replaced = {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else {
            return Err(type_error("invalid dictionary object"));
        };
        dict.insert(atom, flags, value, setter)
    };
    if replaced.is_some_and(|old| old.flags.is_accessor()) {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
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
    if read_own_slot(vm, id, header, slot.offset).to_bits() != value.to_bits() {
        write_own_slot(vm, id, slot.offset, value)?;
        bump_proto_if_needed(vm, id);
    }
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
        if let Some(value) = crate::builtins::function_legacy::restricted_get(
            vm,
            host,
            recv,
            atom,
            getter,
            entry.setter,
        )? {
            return Ok(Some(value));
        }
        if is_callable(vm, getter) {
            let value = vm.call_value_weighted(getter, recv, &[], host, ACCESSOR_STACK_WEIGHT)?;
            return Ok(Some(value));
        }
        return Ok(Some(Value::UNDEFINED));
    }
    Ok(Some(entry.value))
}
pub(super) type GetStep = Option<(Option<Value>, Option<ObjectId>)>;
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
pub(super) fn get_primitive_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    if let Some(id) = recv.as_string() {
        if atom == Atom::LENGTH {
            let length = vm.heap.strings.len(id);
            return Ok(Value::from_i32(length as i32));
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

pub(super) fn get_on_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
) -> Result<GetStep, JsError> {
    get_on_object_with(vm, host, id, recv, atom, true)
}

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
        let value = host.host_get_prop(vm, header.host_handle(), recv, atom)?;
        return Ok(Some((Some(value), None)));
    }
    if is_proxy_object(header) {
        normalize_proxy(vm, id, header);
        let value = proxy::proxy_get(vm, host, id, atom, recv)?;
        return Ok(Some((Some(value), None)));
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
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        let value = if typed_numeric_index_valid(vm, host, id, index) {
            typed_array_get_with_host(vm, host, id, index as u32).unwrap_or(Value::UNDEFINED)
        } else {
            Value::UNDEFINED
        };
        return Ok(Some((Some(value), None)));
    }
    if header.kind == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && let Some((_, value)) = super::arguments::mapped_props(vm, id, index)
    {
        return Ok(Some((Some(value), None)));
    }
    if let Some(value) = dense_element(vm, header, atom) {
        return Ok(Some((Some(value), None)));
    }
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return Ok(Some((
            Some(current_array_length(vm, id, header, atom)),
            None,
        )));
    }
    if header.shape == ShapeId::DICT {
        if let Some(value) = get_dict_property(vm, host, header.aux, recv, atom)? {
            return Ok(Some((Some(value), None)));
        }
    } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        let value = read_own_slot(vm, id, header, slot.offset);
        if slot.flags.is_accessor() {
            let (getter, setter) = read_shaped_accessor(vm, slot.flags, value);
            if let Some(res) = crate::builtins::function_legacy::restricted_get(
                vm, host, recv, atom, getter, setter,
            )? {
                return Ok(Some((Some(res), None)));
            }
            let result = if is_callable(vm, getter) {
                vm.call_value_weighted(getter, recv, &[], host, ACCESSOR_STACK_WEIGHT)?
            } else {
                Value::UNDEFINED
            };
            return Ok(Some((Some(result), None)));
        }
        return Ok(Some((Some(value), None)));
    }
    if typed_length
        && recv.as_object() == Some(id)
        && header.kind == ObjectKind::TypedArray
        && atom == Atom::LENGTH
        && typed_view(vm, id).is_some_and(|view| view.kind != crate::realm::TYPED_DATA_VIEW)
        && super::ic::typed_length_fill(vm, id)
    {
        crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
        let length = typed_view(vm, id).map_or(0, |view| view.length);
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
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return Ok(false);
        };
        let Some(entry) = dict.get(atom).copied() else {
            return Ok(false);
        };
        if entry.flags.is_accessor() {
            let setter = entry.setter;
            if is_callable(vm, setter) {
                vm.call_value_weighted(setter, recv, &[value], host, ACCESSOR_STACK_WEIGHT)?;
            } else if strict {
                return Err(property_errors::read_only(vm, recv, atom));
            }
            return Ok(true);
        }
        if !entry.flags.is_writable() {
            if strict {
                return Err(property_errors::read_only(vm, recv, atom));
            }
            return Ok(false);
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
        let raw = read_own_slot(vm, id, header, slot.offset);
        let (_, setter) = read_shaped_accessor(vm, slot.flags, raw);
        if is_callable(vm, setter) {
            vm.call_value_weighted(setter, recv, &[value], host, ACCESSOR_STACK_WEIGHT)?;
        } else if strict {
            return Err(property_errors::read_only(vm, recv, atom));
        }
        return Ok(true);
    }
    if !slot.flags.is_writable() {
        return if strict {
            Err(property_errors::read_only(vm, recv, atom))
        } else {
            Ok(false)
        };
    }
    if read_own_slot(vm, id, header, slot.offset).to_bits() != value.to_bits() {
        write_own_slot(vm, id, slot.offset, value)?;
        bump_proto_if_needed(vm, id);
    }
    Ok(true)
}
fn current_frame_strict(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT))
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
pub(super) fn remove_dense_element(vm: &mut Vm, id: ObjectId, index: u32) -> Result<bool, JsError> {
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
    let header = super::observe_closure_meta(vm, id, vm.heap.header(id), atom);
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
        && let Some((flags, _)) = super::arguments::mapped_props(vm, id, index)
    {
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
    if let Some(deleted) = super::plain_object::delete(vm, id, atom, false) {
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
        normalize_proxy(vm, id, header);
        return proxy::proxy_delete_property(vm, host, id, atom);
    }
    delete_own_key(vm, host, id, atom)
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
    if let Some(id) = vm
        .global_object
        .filter(|&id| result && value.as_object() == Some(id))
    {
        super::sync_global_definition(vm, id, atom);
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
pub fn own_enumerable_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
) -> Result<Vec<Value>, JsError> {
    crate::builtins::object::own_enumerable_keys(vm, host, target)
}
#[rustfmt::skip]
pub(super) fn closure_has_prototype(vm: &Vm, header: ObjHeader) -> bool {
    if header.flags & crate::builtins::FLAG_NON_CONSTRUCTIBLE != 0 { return false; }
    let Some(flags) = super::upvalue::closure_chunk(header).and_then(|chunk| vm.chunk_flags(chunk)).map(|flags| flags.0) else { return false; };
    const BOUND: u16 = 1 << 15; const ARROW: u16 = crate::compiler::bytecode::ChunkFlags::ARROW; const GENERATOR: u16 = crate::compiler::bytecode::ChunkFlags::GENERATOR; const NON_CTOR: u16 = ARROW | crate::compiler::bytecode::ChunkFlags::ASYNC | crate::compiler::bytecode::ChunkFlags::METHOD; const CTORS: u16 = crate::compiler::bytecode::ChunkFlags::CONSTRUCTOR | crate::compiler::bytecode::ChunkFlags::DERIVED_CTOR;
    if flags & BOUND != 0 { return false; }
    if flags & GENERATOR != 0 { return true; }
    flags & NON_CTOR == 0 && (flags & CTORS == 0 || header.flags & crate::heap::FLAG_CTOR != 0)
}
fn regexp_last_index(vm: &Vm, atom: Atom) -> bool {
    !atom.is_symbol()
        && vm
            .atoms
            .resolve(atom)
            .is_some_and(|text| text == "lastIndex")
}
fn synthetic_own_desc(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
) -> Option<PropDesc> {
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        let writable = header.flags & FLAG_FROZEN == 0;
        return Some(PropDesc::data(
            Value::from_f64(f64::from(array_length(vm, id))),
            writable,
            false,
            false,
        ));
    }
    if header.kind == ObjectKind::RegExp && regexp_last_index(vm, atom) {
        return Some(PropDesc::data(Value::from_i32(0), true, false, false));
    }
    None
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
fn data_desc(value: Value, flags: PropertyFlags) -> PropDesc {
    PropDesc::data(
        value,
        flags.is_writable(),
        flags.contains(PropertyFlags::ENUMERABLE),
        flags.contains(PropertyFlags::CONFIGURABLE),
    )
}
/// Reads an own descriptor of a non-proxy, non-host object at an atom key.
pub(crate) fn own_descriptor_atom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Result<Option<PropDesc>, JsError> {
    let header = vm.heap.header(id);
    let header = super::observe_closure_meta(vm, id, header, atom);
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        let value = if typed_numeric_index_valid(vm, host, id, index) {
            typed_array_get_with_host(vm, host, id, index as u32)
        } else {
            None
        };
        return Ok(value.map(|value| PropDesc::data(value, true, true, true)));
    }
    if header.kind == ObjectKind::Arguments
        && let Some(index) = atom_index(vm, atom)
        && let Some((flags, value)) = super::arguments::mapped_props(vm, id, index)
    {
        return Ok(Some(data_desc(value, flags)));
    }
    if let Some(value) = dense_element(vm, header, atom) {
        return Ok(Some(data_desc(value, element_flags(header))));
    }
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
        let value = read_own_slot(vm, id, header, slot.offset);
        if slot.flags.is_accessor() {
            let (getter, setter) = read_shaped_accessor(vm, slot.flags, value);
            return Ok(Some(PropDesc::accessor(
                getter,
                setter,
                slot.flags.contains(PropertyFlags::ENUMERABLE),
                slot.flags.contains(PropertyFlags::CONFIGURABLE),
            )));
        }
        return Ok(Some(data_desc(value, slot.flags)));
    }
    Ok(synthetic_own_desc(vm, id, header, atom))
}
/// Implements the `in` operator with dense elements and proxy support.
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
        if value.is_string() && atom == Atom::LENGTH {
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
