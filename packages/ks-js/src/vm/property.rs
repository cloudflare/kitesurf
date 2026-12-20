// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ordinary object [[Get]], [[Set]], [[Has]], [[Delete]] and element operations.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind, ObjHeader};
use crate::host::{HostHooks, PropDesc};
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::Vm;

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

pub(crate) fn atom_text_is(vm: &Vm, atom: Atom, name: &str) -> bool {
    vm.atoms.resolve(atom).is_some_and(|text| text == name)
}

pub(crate) fn atom_key_value(vm: &mut Vm, atom: Atom) -> Value {
    if let Some(symbol) = atom.symbol_id() {
        return Value::from_symbol(symbol);
    }
    let text = vm.atoms.resolve(atom).unwrap_or("");
    let id = vm.heap.strings.intern_str(text);
    Value::from_string(id)
}

/// Reads an own data property at `offset` from an ordinary object.
pub(crate) fn read_own_slot(vm: &Vm, id: ObjectId, header: ObjHeader, offset: u16) -> Value {
    if offset < u16::from(header.inline_cap) {
        return vm.heap.inline_value(id, offset as u8);
    }
    let overflow = offset - u16::from(header.inline_cap);
    vm.heap
        .overflows
        .get_raw(header.aux)
        .and_then(|values| values.get(overflow as usize).copied())
        .unwrap_or(Value::UNDEFINED)
}

fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & crate::heap::FLAG_CALLABLE != 0)
}

/// Writes an own data property at `offset`, allocating an overflow buffer if needed.
pub(crate) fn write_own_slot(
    vm: &mut Vm,
    id: ObjectId,
    offset: u16,
    value: Value,
) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    if offset < u16::from(header.inline_cap) {
        vm.heap.set_inline_value(id, offset as u8, value);
        return Ok(());
    }
    let overflow_index = (offset - u16::from(header.inline_cap)) as usize;
    let mut header = header;
    let vec_handle = if header.aux == 0 {
        let mut values = Vec::with_capacity(overflow_index + 1);
        values.resize(overflow_index + 1, Value::UNDEFINED);
        let overflow = vm.heap.alloc_overflow(values);
        header.aux = overflow.raw();
        vm.heap.set_header(id, &header);
        Some(overflow.raw())
    } else {
        Some(header.aux)
    };
    let Some(raw) = vec_handle else {
        return Err(type_error("invalid property overflow buffer"));
    };
    let Some(values) = vm.heap.overflows.get_raw_mut(raw) else {
        return Err(type_error("invalid property overflow buffer"));
    };
    if values.len() <= overflow_index {
        values.resize(overflow_index + 1, Value::UNDEFINED);
    }
    values[overflow_index] = value;
    Ok(())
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

fn convert_to_dict(vm: &mut Vm, id: ObjectId) -> Result<(), JsError> {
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

fn bump_proto_if_needed(vm: &mut Vm, id: ObjectId) {
    let header = vm.heap.header(id);
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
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
    if header.shape == ShapeId::PROXY {
        return Err(type_error("Proxy defineProperty is not supported yet"));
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

pub(crate) fn shape_has_prop(vm: &Vm, shape: ShapeId, atom: Atom) -> bool {
    vm.heap.shapes.lookup(shape, atom).is_some()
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

type GetStep = Option<(Option<Value>, Option<ObjectId>)>;

/// Implements `[[Get]]` with a receiver and an atom key.
pub fn get_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    let Some(id) = recv.as_object() else {
        return get_primitive_property(vm, host, recv, atom);
    };
    let mut current = id;
    while let Some(next) = get_on_object(vm, host, current, recv, atom)? {
        if let Some(value) = next.0 {
            return Ok(value);
        }
        let Some(proto) = next.1 else {
            break;
        };
        current = proto;
    }
    Ok(Value::UNDEFINED)
}

fn get_primitive_property(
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
        if let Some(proto) = vm.intrinsics.string_proto {
            return get_property(vm, host, Value::from_object(proto), atom);
        }
        return Ok(Value::UNDEFINED);
    }
    if recv.is_number() {
        if let Some(proto) = vm.intrinsics.number_proto {
            return get_property(vm, host, Value::from_object(proto), atom);
        }
        return Ok(Value::UNDEFINED);
    }
    if recv.is_bool() {
        if let Some(proto) = vm.intrinsics.boolean_proto {
            return get_property(vm, host, Value::from_object(proto), atom);
        }
        return Ok(Value::UNDEFINED);
    }
    Ok(Value::UNDEFINED)
}

fn get_on_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
) -> Result<GetStep, JsError> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let key = atom_key_value(vm, atom);
        let value = host.host_get_prop(vm, header.host_handle(), recv, atom)?;
        let _ = key;
        return Ok(Some((Some(value), None)));
    }
    if header.shape == ShapeId::PROXY {
        return Err(type_error("Proxy property access is not supported yet"));
    }
    if header.shape == ShapeId::DICT {
        if let Some(value) = get_dict_property(vm, host, header.aux, recv, atom)? {
            return Ok(Some((Some(value), None)));
        }
        return Ok(Some((None, header.proto)));
    }
    if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        let value = read_own_slot(vm, id, header, slot.offset);
        return Ok(Some((Some(value), None)));
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        let length = array_length(vm, id);
        return Ok(Some((Some(Value::from_number(f64::from(length))), None)));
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

/// Implements `[[Set]]` for an atom key.
pub fn set_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
        return Ok(false);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let result = host.host_set_prop(vm, header.host_handle(), target, atom, value)?;
        if !result && strict {
            return Err(type_error("cannot set property on host object"));
        }
        return Ok(result);
    }
    if header.shape == ShapeId::PROXY {
        return Err(type_error("Proxy property write is not supported yet"));
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        return set_array_length(vm, id, value);
    }
    if try_set_own(vm, host, id, target, atom, value, strict)? {
        return Ok(true);
    }
    if set_on_proto(vm, host, id, target, atom, value, strict)? {
        return Ok(true);
    }
    if header.flags & FLAG_EXTENSIBLE == 0 || !header.is_extensible() {
        if strict {
            return Err(type_error("cannot add property to non-extensible object"));
        }
        return Ok(false);
    }
    let created = define_data_property(vm, host, id, atom, value, PropertyFlags::DEFAULT)?;
    if !created && strict {
        return Err(type_error("cannot define property"));
    }
    Ok(created)
}

fn try_set_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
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
        if strict {
            return Err(type_error("property is not writable"));
        }
        return Ok(false);
    }
    write_own_slot(vm, id, slot.offset, value)?;
    bump_proto_if_needed(vm, id);
    Ok(true)
}

fn set_on_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let mut current = vm.heap.header(id).proto;
    while let Some(proto) = current {
        let header = vm.heap.header(proto);
        if header.kind == ObjectKind::Host {
            return Ok(false);
        }
        if header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && let Some(entry) = dict.get(atom).copied()
            {
                return invoke_proto_setter(vm, host, entry, recv, value, strict);
            }
        } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
            if !slot.flags.is_writable() {
                if strict {
                    return Err(type_error("inherited property is not writable"));
                }
                return Ok(false);
            }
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

/// Implements `[[HasProperty]]`.
pub fn has_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    let Some(mut current) = value.as_object() else {
        if value.is_string() && atom_text_is(vm, atom, "length") {
            return Ok(true);
        }
        return Ok(false);
    };
    while let Some(id) = Some(current) {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            let base = vm.enter_roots();
            let key = atom_key_value(vm, atom);
            vm.root_temp(key);
            let result = host.host_has_prop(vm, header.host_handle(), key);
            vm.exit_roots(base);
            return result;
        }
        if header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && dict.contains_key(atom)
            {
                return Ok(true);
            }
        } else if vm.heap.shapes.lookup(header.shape, atom).is_some() {
            return Ok(true);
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

/// Implements `[[Delete]]` for a string key.
pub fn delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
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
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
            && let Some(entry) = dict.get(atom)
            && !entry.flags.contains(PropertyFlags::CONFIGURABLE)
        {
            return Ok(false);
        }
        if let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux) {
            dict.remove(atom);
        }
        bump_proto_if_needed(vm, id);
        return Ok(true);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(true);
    };
    if !slot.flags.contains(PropertyFlags::CONFIGURABLE) {
        return Ok(false);
    }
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
    bump_proto_if_needed(vm, id);
    Ok(true)
}

/// Returns the dense element length of an array-like object.
pub(crate) fn array_length(vm: &Vm, id: ObjectId) -> u32 {
    let header = vm.heap.header(id);
    header
        .elements
        .map(|elements| vm.heap.elements.len(elements))
        .unwrap_or(0)
}

fn set_array_length(vm: &mut Vm, id: ObjectId, value: Value) -> Result<bool, JsError> {
    let number = super::ops::to_number(vm, value)?;
    if !number.is_finite() || number < 0.0 || number.fract() != 0.0 {
        return Err(JsError::new(ErrorKind::RangeError, "invalid array length"));
    }
    let length = number as u32;
    let header = vm.heap.header(id);
    let Some(elements_id) = header.elements else {
        return Ok(true);
    };
    let Some(kind) = vm.heap.elements.get_mut(elements_id) else {
        return Ok(true);
    };
    match kind {
        crate::heap::ElementsKind::PackedI32(data) => data.resize(length as usize, 0),
        crate::heap::ElementsKind::PackedF64(data) => data.resize(length as usize, 0.0),
        crate::heap::ElementsKind::PackedValues(data) => data.resize(length as usize, Value::EMPTY),
        crate::heap::ElementsKind::Sparse(map) => map.retain(|key, _| *key < length),
        crate::heap::ElementsKind::Empty => {}
    }
    Ok(true)
}

fn index_of_key(vm: &Vm, key: Value) -> Option<u32> {
    if let Some(index) = key.as_i32() {
        return u32::try_from(index).ok();
    }
    if key.is_f64() {
        let number = key.as_f64_unchecked();
        if number.is_finite() && number >= 0.0 && number.fract() == 0.0 && number <= u32::MAX as f64
        {
            return Some(number as u32);
        }
    }
    let _ = vm;
    None
}

#[inline]
pub(crate) fn fast_typed_get_inline(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    let view = typed_view(vm, id)?;
    let kind = view.kind;
    if kind == crate::realm::TYPED_DATA_VIEW {
        return None;
    }
    if index >= view.length {
        return Some(Value::UNDEFINED);
    }
    if !matches!(
        kind,
        crate::realm::TYPED_UINT8
            | crate::realm::TYPED_UINT8_CLAMPED
            | crate::realm::TYPED_INT32
            | crate::realm::TYPED_UINT32
    ) {
        return fast_typed_get(vm, id, index);
    }
    let Some(buffer) = view.buffer else {
        return Some(Value::UNDEFINED);
    };
    let (bkind, bpayload) = vm.heap.kind_payload_of(buffer);
    if bkind != ObjectKind::ArrayBuffer {
        return Some(Value::UNDEFINED);
    }
    let Some(data) = vm.heap.array_buffers.get_raw(bpayload) else {
        return Some(Value::UNDEFINED);
    };
    if kind == crate::realm::TYPED_UINT8 || kind == crate::realm::TYPED_UINT8_CLAMPED {
        let offset = view.byte_offset as usize + index as usize;
        return Some(
            data.bytes
                .get(offset)
                .map_or(Value::UNDEFINED, |&b| Value::from_i32(i32::from(b))),
        );
    }
    let offset = view.byte_offset as usize + index as usize * 4;
    let Some(slice) = data.bytes.get(offset..offset + 4) else {
        return Some(Value::UNDEFINED);
    };
    let raw = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
    if kind == crate::realm::TYPED_INT32 {
        Some(Value::from_i32(raw as i32))
    } else {
        Some(Value::from_number(f64::from(raw)))
    }
}

#[inline]
pub(crate) fn fast_typed_set_inline(
    vm: &mut Vm,
    id: ObjectId,
    index: u32,
    value: Value,
) -> Option<bool> {
    let view = typed_view(vm, id)?;
    let kind = view.kind;
    if kind == crate::realm::TYPED_DATA_VIEW {
        return None;
    }
    if index >= view.length {
        return Some(true);
    }
    if !matches!(
        kind,
        crate::realm::TYPED_UINT8 | crate::realm::TYPED_INT32 | crate::realm::TYPED_UINT32
    ) || !value.is_i32()
    {
        return fast_typed_set(vm, id, index, value);
    }
    let buffer = view.buffer?;
    let (bkind, bpayload) = vm.heap.kind_payload_of(buffer);
    if bkind != ObjectKind::ArrayBuffer {
        return Some(true);
    }
    let Some(data) = vm.heap.array_buffers.get_raw_mut(bpayload) else {
        return Some(true);
    };
    let int = value.as_i32_unchecked();
    if kind == crate::realm::TYPED_UINT8 {
        let offset = view.byte_offset as usize + index as usize;
        let Some(dst) = data.bytes.get_mut(offset) else {
            return Some(true);
        };
        *dst = int as u8;
        return Some(true);
    }
    let offset = view.byte_offset as usize + index as usize * 4;
    let Some(dst) = data.bytes.get_mut(offset..offset + 4) else {
        return Some(true);
    };
    if kind == crate::realm::TYPED_INT32 {
        dst.copy_from_slice(&int.to_le_bytes());
    } else {
        dst.copy_from_slice(&(int as u32).to_le_bytes());
    }
    Some(true)
}

/// Implements `[[Get]]` for a runtime key value.
pub fn get_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    key: Value,
) -> Result<Value, JsError> {
    if let Some(index) = index_of_key(vm, key) {
        return get_index(vm, host, recv, index);
    }
    let atom = super::ops::value_to_atom(vm, key)?;
    get_property(vm, host, recv, atom)
}

#[inline]
fn typed_view(vm: &Vm, id: ObjectId) -> Option<crate::heap::TypedArrayData> {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::TypedArray {
        return None;
    }
    vm.heap.typed_arrays.get_raw(payload).copied()
}

#[inline]
pub(crate) fn fast_typed_get(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return None;
    }
    if index >= view.length {
        return Some(Value::UNDEFINED);
    }
    let size = crate::realm::typed_elem_size(view.kind);
    if size == 0 {
        return Some(Value::UNDEFINED);
    }
    let Some(buffer) = view.buffer else {
        return Some(Value::UNDEFINED);
    };
    let (bkind, bpayload) = vm.heap.kind_payload_of(buffer);
    if bkind != ObjectKind::ArrayBuffer {
        return Some(Value::UNDEFINED);
    }
    let Some(data) = vm.heap.array_buffers.get_raw(bpayload) else {
        return Some(Value::UNDEFINED);
    };
    let offset = view.byte_offset as usize + index as usize * size;
    let value = match view.kind {
        crate::realm::TYPED_UINT8 | crate::realm::TYPED_UINT8_CLAMPED => data
            .bytes
            .get(offset)
            .map_or(Value::UNDEFINED, |&b| Value::from_i32(i32::from(b))),
        crate::realm::TYPED_INT8 => data
            .bytes
            .get(offset)
            .map_or(Value::UNDEFINED, |&b| Value::from_i32(i32::from(b as i8))),
        crate::realm::TYPED_INT16 | crate::realm::TYPED_UINT16 => {
            let Some(slice) = data.bytes.get(offset..offset + 2) else {
                return Some(Value::UNDEFINED);
            };
            let raw = i16::from_le_bytes([slice[0], slice[1]]);
            Value::from_i32(if view.kind == crate::realm::TYPED_INT16 {
                i32::from(raw)
            } else {
                i32::from(raw as u16)
            })
        }
        crate::realm::TYPED_INT32 => {
            let Some(slice) = data.bytes.get(offset..offset + 4) else {
                return Some(Value::UNDEFINED);
            };
            Value::from_i32(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        }
        crate::realm::TYPED_UINT32 => {
            let Some(slice) = data.bytes.get(offset..offset + 4) else {
                return Some(Value::UNDEFINED);
            };
            let raw = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            Value::from_number(f64::from(raw))
        }
        crate::realm::TYPED_FLOAT32 => {
            let Some(slice) = data.bytes.get(offset..offset + 4) else {
                return Some(Value::UNDEFINED);
            };
            Value::from_f64(f64::from(f32::from_le_bytes([
                slice[0], slice[1], slice[2], slice[3],
            ])))
        }
        crate::realm::TYPED_FLOAT64 => {
            let Some(slice) = data.bytes.get(offset..offset + 8) else {
                return Some(Value::UNDEFINED);
            };
            Value::from_f64(f64::from_le_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ]))
        }
        _ => Value::UNDEFINED,
    };
    Some(value)
}

#[inline]
pub(crate) fn fast_typed_set(vm: &mut Vm, id: ObjectId, index: u32, value: Value) -> Option<bool> {
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return None;
    }
    if index >= view.length {
        return Some(true);
    }
    let size = crate::realm::typed_elem_size(view.kind);
    if size == 0 {
        return Some(true);
    }
    let is_float = matches!(
        view.kind,
        crate::realm::TYPED_FLOAT32 | crate::realm::TYPED_FLOAT64
    );
    if !is_float && !value.is_i32() {
        return None;
    }
    if !value.is_i32() && !value.is_f64() {
        return None;
    }
    let buffer = view.buffer?;
    let (bkind, bpayload) = vm.heap.kind_payload_of(buffer);
    if bkind != ObjectKind::ArrayBuffer {
        return Some(true);
    }
    let offset = view.byte_offset as usize + index as usize * size;
    let data = vm.heap.array_buffers.get_raw_mut(bpayload)?;
    let int = if value.is_i32() {
        value.as_i32_unchecked()
    } else {
        0
    };
    match view.kind {
        crate::realm::TYPED_INT8 | crate::realm::TYPED_UINT8 => {
            let Some(dst) = data.bytes.get_mut(offset) else {
                return Some(true);
            };
            *dst = int as u8;
        }
        crate::realm::TYPED_UINT8_CLAMPED => {
            let Some(dst) = data.bytes.get_mut(offset) else {
                return Some(true);
            };
            *dst = int.clamp(0, 255) as u8;
        }
        crate::realm::TYPED_INT16 | crate::realm::TYPED_UINT16 => {
            let Some(dst) = data.bytes.get_mut(offset..offset + 2) else {
                return Some(true);
            };
            dst.copy_from_slice(&(int as u16).to_le_bytes());
        }
        crate::realm::TYPED_INT32 => {
            let Some(dst) = data.bytes.get_mut(offset..offset + 4) else {
                return Some(true);
            };
            dst.copy_from_slice(&int.to_le_bytes());
        }
        crate::realm::TYPED_UINT32 => {
            let Some(dst) = data.bytes.get_mut(offset..offset + 4) else {
                return Some(true);
            };
            dst.copy_from_slice(&(int as u32).to_le_bytes());
        }
        crate::realm::TYPED_FLOAT32 => {
            let number = if value.is_i32() {
                f64::from(int)
            } else {
                value.as_f64_unchecked()
            };
            let Some(dst) = data.bytes.get_mut(offset..offset + 4) else {
                return Some(true);
            };
            dst.copy_from_slice(&(number as f32).to_le_bytes());
        }
        crate::realm::TYPED_FLOAT64 => {
            let number = if value.is_i32() {
                f64::from(int)
            } else {
                value.as_f64_unchecked()
            };
            let Some(dst) = data.bytes.get_mut(offset..offset + 8) else {
                return Some(true);
            };
            dst.copy_from_slice(&number.to_le_bytes());
        }
        _ => return None,
    }
    Some(true)
}

fn typed_array_get(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW || index >= view.length {
        return None;
    }
    let size = crate::realm::typed_elem_size(view.kind);
    if size == 0 {
        return None;
    }
    let buffer = view.buffer?;
    let header = vm.heap.header(buffer);
    if header.kind != ObjectKind::ArrayBuffer {
        return None;
    }
    let data = vm.heap.array_buffers.get_raw(header.payload as u32)?;
    let offset = view.byte_offset as usize + index as usize * size;
    let bytes = data.bytes.get(offset..offset + size)?;
    Some(match view.kind {
        crate::realm::TYPED_INT8 => Value::from_i32(i32::from(bytes[0] as i8)),
        crate::realm::TYPED_UINT8 | crate::realm::TYPED_UINT8_CLAMPED => {
            Value::from_i32(i32::from(bytes[0]))
        }
        crate::realm::TYPED_INT16 => {
            Value::from_i32(i32::from(i16::from_le_bytes([bytes[0], bytes[1]])))
        }
        crate::realm::TYPED_UINT16 => {
            Value::from_i32(i32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
        }
        crate::realm::TYPED_INT32 => {
            Value::from_i32(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        crate::realm::TYPED_UINT32 => Value::from_number(f64::from(u32::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        crate::realm::TYPED_FLOAT32 => Value::from_f64(f64::from(f32::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        crate::realm::TYPED_FLOAT64 => Value::from_f64(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        _ => return None,
    })
}

fn typed_array_set(
    vm: &mut Vm,
    id: ObjectId,
    index: u32,
    value: Value,
) -> Option<Result<(), JsError>> {
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return None;
    }
    if index >= view.length {
        return Some(Ok(()));
    }
    let size = crate::realm::typed_elem_size(view.kind);
    if size == 0 {
        return Some(Ok(()));
    }
    let number = match super::ops::to_number(vm, value) {
        Ok(number) => number,
        Err(error) => return Some(Err(error)),
    };
    let mut encoded = [0u8; 8];
    let int_kind = matches!(
        view.kind,
        crate::realm::TYPED_INT8
            | crate::realm::TYPED_UINT8
            | crate::realm::TYPED_INT16
            | crate::realm::TYPED_UINT16
            | crate::realm::TYPED_INT32
            | crate::realm::TYPED_UINT32
    );
    let integer = if int_kind {
        match super::ops::to_int32(vm, value) {
            Ok(integer) => integer,
            Err(error) => return Some(Err(error)),
        }
    } else {
        0
    };
    match view.kind {
        crate::realm::TYPED_INT8 | crate::realm::TYPED_UINT8 => {
            encoded[0] = integer as u8;
        }
        crate::realm::TYPED_UINT8_CLAMPED => {
            let clamped = if number.is_nan() {
                0.0
            } else {
                number.clamp(0.0, 255.0).round()
            };
            encoded[0] = clamped as u8;
        }
        crate::realm::TYPED_INT16 | crate::realm::TYPED_UINT16 => {
            let raw = integer as u16;
            encoded[..2].copy_from_slice(&raw.to_le_bytes());
        }
        crate::realm::TYPED_INT32 => {
            encoded[..4].copy_from_slice(&integer.to_le_bytes());
        }
        crate::realm::TYPED_UINT32 => {
            let raw = integer as u32;
            encoded[..4].copy_from_slice(&raw.to_le_bytes());
        }
        crate::realm::TYPED_FLOAT32 => {
            encoded[..4].copy_from_slice(&(number as f32).to_le_bytes());
        }
        crate::realm::TYPED_FLOAT64 => {
            encoded[..8].copy_from_slice(&number.to_le_bytes());
        }
        _ => return None,
    }
    let buffer = view.buffer?;
    let header = vm.heap.header(buffer);
    if header.kind != ObjectKind::ArrayBuffer {
        return Some(Ok(()));
    }
    let offset = view.byte_offset as usize + index as usize * size;
    let data = vm.heap.array_buffers.get_raw_mut(header.payload as u32)?;
    if let Some(target) = data.bytes.get_mut(offset..offset + size) {
        target.copy_from_slice(&encoded[..size]);
    }
    Some(Ok(()))
}

fn get_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    index: u32,
) -> Result<Value, JsError> {
    if let Some(id) = recv.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            return host.host_get_elem(vm, header.host_handle(), index);
        }
        if header.kind == ObjectKind::TypedArray {
            if let Some(value) = typed_array_get(vm, id, index) {
                return Ok(value);
            }
            if typed_view(vm, id).is_some_and(|view| view.kind != crate::realm::TYPED_DATA_VIEW) {
                return Ok(Value::UNDEFINED);
            }
        }
        if let Some(elements_id) = header.elements
            && let Some(value) = vm.heap.elements.get_elem(elements_id, index)
            && !value.is_empty()
        {
            return Ok(value);
        }
        let atom = super::ops::value_to_atom(vm, Value::from_i32(index as i32))?;
        return get_property(vm, host, recv, atom);
    }
    if let Some(id) = recv.as_string() {
        let length = vm.heap.strings.len(id);
        if index < length {
            let units = vm.heap.strings.code_units(id);
            let unit = units.get(index as usize).copied().unwrap_or(0);
            let bytes = [u8::try_from(unit).unwrap_or(0)];
            let text = if unit <= 0xFF {
                vm.heap.strings.intern_latin1(&bytes)
            } else {
                vm.heap.strings.intern_utf16(&[unit])
            };
            return Ok(Value::from_string(text));
        }
    }
    let atom = super::ops::value_to_atom(vm, Value::from_i32(index as i32))?;
    get_property(vm, host, recv, atom)
}

/// Implements `[[Set]]` for a runtime key value.
pub fn set_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    if let Some(index) = index_of_key(vm, key) {
        return set_index(vm, host, target, index, value, strict);
    }
    let atom = super::ops::value_to_atom(vm, key)?;
    set_property(vm, host, target, atom, value, strict)
}

fn set_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    index: u32,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
        return Ok(false);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let result = host.host_set_elem(vm, header.host_handle(), index, value)?;
        if !result && strict {
            return Err(type_error("cannot set element on host object"));
        }
        return Ok(result);
    }
    if header.shape == ShapeId::PROXY {
        return Err(type_error("Proxy element write is not supported yet"));
    }
    if header.kind == ObjectKind::TypedArray {
        match typed_array_set(vm, id, index, value) {
            Some(Ok(())) => return Ok(true),
            Some(Err(error)) => return Err(error),
            None => {}
        }
    }
    if let Some(elements_id) = header.elements
        && vm.heap.elements.set_elem(elements_id, index, value)
    {
        return Ok(true);
    }
    if !header.is_extensible() {
        if strict {
            return Err(type_error("cannot add element to non-extensible object"));
        }
        return Ok(false);
    }
    let mut kind = crate::heap::ElementsKind::Empty;
    kind.set(index, value);
    let elements_id: ElementsId = vm.heap.alloc_elements(kind);
    let mut next = header;
    next.elements = Some(elements_id);
    vm.heap.set_header(id, &next);
    bump_proto_if_needed(vm, id);
    Ok(true)
}

fn delete_dense_element(kind: &mut crate::heap::ElementsKind, index: u32) {
    match kind {
        crate::heap::ElementsKind::PackedI32(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = 0;
            }
        }
        crate::heap::ElementsKind::PackedF64(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = 0.0;
            }
        }
        crate::heap::ElementsKind::PackedValues(data) => {
            if let Some(slot) = data.get_mut(index as usize) {
                *slot = Value::EMPTY;
            }
        }
        crate::heap::ElementsKind::Sparse(map) => {
            map.remove(&index);
        }
        crate::heap::ElementsKind::Empty => {}
    }
}

/// Deletes an indexed element, returning the boolean delete result.
pub(crate) fn delete_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<bool, JsError> {
    let Some(index) = index_of_key(vm, key) else {
        let atom = super::ops::value_to_atom(vm, key)?;
        return delete_property(vm, host, target, atom);
    };
    let Some(id) = target.as_object() else {
        return Ok(true);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return host.host_delete_prop(vm, header.host_handle(), key);
    }
    if let Some(elements_id) = header.elements
        && let Some(kind) = vm.heap.elements.get_mut(elements_id)
    {
        delete_dense_element(kind, index);
    }
    Ok(true)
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
        return host.host_own_keys(vm, header.host_handle());
    }
    let mut keys: Vec<Value> = Vec::new();
    let element_length = array_length(vm, id);
    for index in 0..element_length {
        let Some(elements_id) = header.elements else {
            break;
        };
        if let Some(value) = vm.heap.elements.get_elem(elements_id, index)
            && !value.is_empty()
        {
            keys.push(Value::from_i32(index as i32));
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
    let atom = super::ops::value_to_atom(vm, key)?;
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
            return Ok(Some(PropDesc::data(
                entry.value,
                flags.is_writable(),
                flags.contains(PropertyFlags::ENUMERABLE),
                flags.contains(PropertyFlags::CONFIGURABLE),
            )));
        }
        return Ok(None);
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return Ok(None);
    };
    let value = read_own_slot(vm, id, header, slot.offset);
    Ok(Some(PropDesc::data(
        value,
        slot.flags.is_writable(),
        slot.flags.contains(PropertyFlags::ENUMERABLE),
        slot.flags.contains(PropertyFlags::CONFIGURABLE),
    )))
}
