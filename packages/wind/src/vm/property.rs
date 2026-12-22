// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Ordinary object [[Get]], [[Set]], [[Has]], [[Delete]] and element operations.
use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use super::Vm;
mod spread;
#[cfg(test)]
mod assignment_tests;
use super::inherited_set::{Inherited, set_on_proto};
use super::property_cold::{atom_index, get_on_object, get_primitive_property, try_set_own};
pub(crate) use super::property_cold::{define_accessor_property, define_data_property, delete_index};
pub use super::property_cold::{delete_property, get_own_property_desc, own_enumerable_keys};
pub(crate) fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}
pub(crate) use super::ic::element_value_to_index as index_of_key;
use super::reflect_api::nullish_error;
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
pub(super) type Entry = (PropertyFlags, Value, Value);
pub(super) const MISSING: Entry = (PropertyFlags::NONE, Value::UNDEFINED, Value::UNDEFINED);
pub(super) fn own_private(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Entry> {
    let h = vm.heap.header(id);
    if h.shape == ShapeId::DICT {
        let e = vm.heap.dicts.get_raw(h.aux)?.get(atom).copied()?;
        return Some((e.flags, e.value, e.setter));
    }
    let s = vm.heap.shapes.lookup(h.shape, atom)?;
    let v = read_own_slot(vm, id, h, s.offset);
    Some((s.flags, v, Value::UNDEFINED))
}
pub(super) fn find_private(vm: &Vm, id: ObjectId, atom: Atom) -> Option<ObjectId> {
    own_private(vm, id, atom).map(|_| id)
}
pub(super) fn find_hidden(vm: &Vm, id: ObjectId, atom: Atom) -> Option<ObjectId> {
    let mut cur = Some(id);
    while let Some(o) = cur {
        let h = vm.heap.header(o);
        if h.kind == ObjectKind::Proxy {
            let p = vm.heap.proxies.get_raw(h.payload as u32)?;
            if p.revoked {
                return None;
            }
            cur = p.target.as_object();
            continue;
        }
        if own_private(vm, o, atom).is_some() {
            return Some(o);
        }
        cur = h.proto;
    }
    None
}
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
pub(crate) use super::is_callable_inner as is_callable;
/// Returns the numeric value when `atom` is a canonical numeric index string.
pub(crate) fn canonical_numeric_index(vm: &Vm, atom: Atom) -> Option<f64> {
    let text = vm.atoms.resolve(atom)?;
    if text == "-0" {
        return Some(-0.0);
    }
    let number = crate::builtins::number_ops::string_to_number(text);
    let rendered = crate::builtins::number_ops::number_to_string(number, 10);
    (rendered == text).then_some(number)
}
pub(crate) fn is_integer_indexed(vm: &Vm, id: ObjectId) -> bool {
    typed_view(vm, id).is_some_and(|view| view.kind != crate::realm::TYPED_DATA_VIEW)
}
/// Returns true when `index` is a valid integer index into the typed array.
pub(crate) fn typed_numeric_index_valid(vm: &Vm, id: ObjectId, index: f64) -> bool {
    if !index.is_finite()
        || index.fract() != 0.0
        || (index == 0.0 && index.is_sign_negative())
        || index < 0.0
        || index > f64::from(u32::MAX)
    {
        return false;
    }
    let Some(view) = typed_view(vm, id) else {
        return false;
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW || index >= f64::from(view.length) {
        return false;
    }
    let Some(buffer) = view.buffer else {
        return false;
    };
    let header = vm.heap.header(buffer);
    if header.kind != ObjectKind::ArrayBuffer {
        return false;
    }
    let Some(data) = vm.heap.array_buffers.get_raw(header.payload as u32) else {
        return false;
    };
    !data.detached
        && crate::builtins::typed_array_ops::TypedArrayKind::from_code(view.kind).is_some_and(
            |kind| {
                let size = u64::from(kind.elem_size());
                u64::from(view.byte_offset) + u64::from(view.length) * size
                    <= data.bytes.len() as u64
            },
        )
}
fn own_read_only(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(atom).copied())
            .is_some_and(|entry| !entry.flags.is_accessor() && !entry.flags.is_writable());
    }
    vm.heap
        .shapes
        .lookup(header.shape, atom)
        .is_some_and(|slot| !slot.flags.is_accessor() && !slot.flags.is_writable())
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
pub(crate) fn bump_proto_if_needed(vm: &mut Vm, id: ObjectId) {
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
}
pub(crate) fn shape_has_prop(vm: &Vm, shape: ShapeId, atom: Atom) -> bool {
    vm.heap.shapes.lookup(shape, atom).is_some()
}
/// Implements `[[Get]]` with a receiver and an atom key.
pub fn get_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    if recv.is_nullish() {
        let property = vm.atoms.resolve(atom).unwrap_or("<symbol>");
        return Err(nullish_error(recv, property, false));
    }
    if super::call_cold::is_private_atom(atom) {
        return super::call_cold::get_private(vm, host, recv, atom);
    }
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
/// Implements `[[Set]]` for an atom key.
pub fn set_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    if target.is_nullish() {
        let property = vm.atoms.resolve(atom).unwrap_or("<symbol>");
        return Err(nullish_error(target, property, true));
    }
    if super::call_cold::is_private_atom(atom) {
        return super::call_cold::set_private(vm, host, target, atom, value);
    }
    let Some(id) = target.as_object() else {
        if strict {
            return Err(type_error("cannot create property on primitive value"));
        }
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
    if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
        let allowed = crate::builtins::proxy::proxy_set(vm, host, id, atom, value, target)?;
        if !allowed && strict {
            return Err(type_error("proxy set trap returned false"));
        }
        return Ok(allowed);
    }
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        return typed_array_set_numeric(vm, host, id, index, value);
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        let wrote = set_array_length(vm, host, id, value)?;
        if !wrote && strict {
            return Err(type_error("Cannot assign to read only property"));
        }
        return Ok(wrote);
    }
    if header.kind != ObjectKind::TypedArray
        && (header.kind == ObjectKind::Array || header.elements.is_some())
        && let Some(index) = atom_index(vm, atom)
    {
        return set_ordinary_index(vm, host, id, target, index, value, strict);
    }
    let header = super::observe_closure_meta(vm, id, header, atom);
    if own_read_only(vm, id, atom) {
        if strict {
            return Err(type_error("Cannot assign to read only property"));
        }
        return Ok(false);
    }
    if try_set_own(vm, host, id, target, atom, value, strict)? {
        return Ok(true);
    }
    match set_on_proto(vm, host, id, target, atom, value, strict)? {
        Inherited::Handled => return Ok(true),
        Inherited::Refused => return Ok(false),
        Inherited::Absent => {}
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
/// Implements `[[HasProperty]]`.
pub fn has_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    if super::call_cold::is_private_atom(atom) {
        return super::call_cold::has_private(vm, value, atom);
    }
    let Some(mut current) = value.as_object() else {
        if value.is_string() && atom_text_is(vm, atom, "length") {
            return Ok(true);
        }
        return Ok(false);
    };
    while let Some(id) = Some(current) {
        let header = super::observe_closure_meta(vm, id, vm.heap.header(id), atom);
        if header.kind == ObjectKind::Host {
            let base = vm.enter_roots();
            let key = atom_key_value(vm, atom);
            vm.root_temp(key);
            let result = host.host_has_prop(vm, header.host_handle(), key);
            vm.exit_roots(base);
            return result;
        }
        if header.kind == ObjectKind::TypedArray
            && is_integer_indexed(vm, current)
            && let Some(index) = canonical_numeric_index(vm, atom)
        {
            return Ok(typed_numeric_index_valid(vm, current, index));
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
/// Returns the dense element length of an array-like object.
pub(crate) fn array_length(vm: &Vm, id: ObjectId) -> u32 {
    let header = vm.heap.header(id);
    header
        .elements
        .map(|elements| vm.heap.elements.len(elements))
        .unwrap_or(0)
}
fn attach_hole_elements(vm: &mut Vm, id: ObjectId, length: u32) {
    if length == 0 || length > super::MAX_DENSE_ARRAY_LEN {
        return;
    }
    let holes = vm
        .heap
        .alloc_elements(crate::heap::ElementsKind::PackedValues(vec![
            Value::EMPTY;
            length as usize
        ]));
    let mut header = vm.heap.header(id);
    header.elements = Some(holes);
    vm.heap.set_header(id, &header);
}
fn set_array_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    raw: Value,
) -> Result<bool, JsError> {
    let first = super::ops::to_number(vm, host, raw)?;
    let new_len = crate::builtins::number_ops::to_uint32(first);
    let second = super::ops::to_number(vm, host, raw)?;
    if f64::from(new_len) != second {
        return Err(JsError::new(ErrorKind::RangeError, "invalid array length"));
    }
    let header = vm.heap.header(id);
    if !super::reflect_api::is_array_length_writable(vm, header) {
        return Ok(false);
    }
    let length_atom = vm.atoms.intern("length");
    let stored_len = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(length_atom))
            .and_then(|entry| entry.value.as_f64())
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let current_len =
        array_length(vm, id).max(stored_len.max(0.0).min(f64::from(u32::MAX)) as u32);
    let mut final_len = new_len;
    let mut blocked = false;
    if new_len < current_len {
        if let Some(stop) = array_shrink_stop(vm, id, header, current_len, new_len) {
            final_len = stop.saturating_add(1);
            blocked = true;
        }
    }
    if final_len > super::MAX_DENSE_ARRAY_LEN || vm.heap.header(id).shape == ShapeId::DICT {
        let aux = crate::builtins::reflect::ensure_dict(vm, id)?;
        if let Some(dict) = vm.heap.dicts.get_raw_mut(aux) {
            let flags = dict.get(length_atom).map_or(PropertyFlags::WRITABLE, |e| e.flags);
            dict.insert(
                length_atom,
                flags,
                Value::from_number(f64::from(final_len)),
                Value::UNDEFINED,
            );
        }
        bump_proto_if_needed(vm, id);
    }
    let header = vm.heap.header(id);
    let Some(elements_id) = header.elements else {
        attach_hole_elements(vm, id, final_len);
        return Ok(!blocked);
    };
    let Some(kind) = vm.heap.elements.get_mut(elements_id) else {
        return Ok(!blocked);
    };
    match kind {
        crate::heap::ElementsKind::PackedI32(data) => {
            if final_len as usize <= data.len() {
                data.truncate(final_len as usize);
            } else if final_len <= super::MAX_DENSE_ARRAY_LEN {
                kind.promote_to_values();
                if let crate::heap::ElementsKind::PackedValues(values) = kind {
                    values.resize(final_len as usize, Value::EMPTY);
                }
            }
        }
        crate::heap::ElementsKind::PackedF64(data) => {
            if final_len as usize <= data.len() {
                data.truncate(final_len as usize);
            } else if final_len <= super::MAX_DENSE_ARRAY_LEN {
                kind.promote_to_values();
                if let crate::heap::ElementsKind::PackedValues(values) = kind {
                    values.resize(final_len as usize, Value::EMPTY);
                }
            }
        }
        crate::heap::ElementsKind::PackedValues(data)
            if final_len <= super::MAX_DENSE_ARRAY_LEN =>
        {
            data.resize(final_len as usize, Value::EMPTY)
        }
        crate::heap::ElementsKind::PackedValues(data) => data.truncate(final_len as usize),
        crate::heap::ElementsKind::Sparse(map) => {
            map.retain(|key, _| *key < final_len);
            map.set_length(final_len);
        }
        crate::heap::ElementsKind::Empty => {
            if final_len > 0 && final_len <= super::MAX_DENSE_ARRAY_LEN {
                *kind = crate::heap::ElementsKind::PackedValues(vec![
                    Value::EMPTY;
                    final_len as usize
                ]);
            }
        }
    }
    if final_len < current_len {
        if let Some(dict) = if vm.heap.header(id).shape == ShapeId::DICT {
            vm.heap.dicts.get_raw_mut(vm.heap.header(id).aux)
        } else {
            None
        } {
            let remove: Vec<Atom> = dict
                .iter()
                .filter(|e| {
                    vm.atoms
                        .resolve(e.atom)
                        .and_then(crate::builtins::object::parse_index_string)
                        .is_some_and(|i| i >= final_len)
                })
                .map(|e| e.atom)
                .collect();
            for a in remove {
                dict.remove(a);
            }
        }
    }
    Ok(!blocked)
}

fn array_shrink_stop(
    vm: &Vm,
    _id: ObjectId,
    header: ObjHeader,
    current: u32,
    new_len: u32,
) -> Option<u32> {
    let mut stop: Option<u32> = None;
    let mut note = |index: u32| {
        if index >= new_len && (index < current || header.shape == ShapeId::DICT) {
            stop = Some(stop.map_or(index, |s| s.max(index)));
        }
    };
    if header.flags & (crate::heap::FLAG_SEALED | crate::heap::FLAG_FROZEN) != 0
        && let Some(elements) = header.elements
        && let Some(kind) = vm.heap.elements.get(elements)
    {
        match kind {
            crate::heap::ElementsKind::PackedI32(data) => {
                if !data.is_empty() {
                    note((data.len() as u32).saturating_sub(1));
                }
            }
            crate::heap::ElementsKind::PackedF64(data) => {
                if !data.is_empty() {
                    note((data.len() as u32).saturating_sub(1));
                }
            }
            crate::heap::ElementsKind::PackedValues(data) => {
                for (index, value) in data.iter().enumerate() {
                    if !value.is_empty() {
                        note(index as u32);
                    }
                }
            }
            crate::heap::ElementsKind::Sparse(map) => {
                for (index, value) in map.iter() {
                    if !value.is_empty() {
                        note(*index);
                    }
                }
            }
            crate::heap::ElementsKind::Empty => {}
        }
    }
    if header.shape == ShapeId::DICT
        && let Some(dict) = vm.heap.dicts.get_raw(header.aux)
    {
        for entry in dict.iter() {
            let Some(index) = vm
                .atoms
                .resolve(entry.atom)
                .and_then(crate::builtins::object::parse_index_string)
            else {
                continue;
            };
            if !entry.flags.contains(PropertyFlags::CONFIGURABLE) {
                note(index);
            }
        }
    }
    stop
}
/// Implements `[[Get]]` for a runtime key value.
pub fn get_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    key: Value,
) -> Result<Value, JsError> {
    if recv.is_nullish() {
        let label = super::reflect_api::nullish_key_label(vm, key);
        return Err(nullish_error(recv, &label, false));
    }
    if let Some(index) = index_of_key(vm, key) {
        return get_index(vm, host, recv, index);
    }
    let atom = super::ops::value_to_atom(vm, host, key)?;
    get_property(vm, host, recv, atom)
}
#[inline]
pub(crate) fn typed_view(vm: &Vm, id: ObjectId) -> Option<crate::heap::TypedArrayData> {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::TypedArray {
        return None;
    }
    vm.heap.typed_arrays.get_raw(payload).copied()
}
pub(crate) fn typed_array_get(vm: &mut Vm, id: ObjectId, index: u32) -> Option<Value> {
    use crate::builtins::typed_array_ops::TypedElement;
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW || index >= view.length {
        return None;
    }
    let buffer = view.buffer?;
    let header = vm.heap.header(buffer);
    if header.kind != ObjectKind::ArrayBuffer {
        return None;
    }
    let element = {
        let data = vm.heap.array_buffers.get_raw(header.payload as u32)?;
        crate::builtins::typed_array_ops::get_elem(data, &view, index).ok()??
    };
    match element {
        TypedElement::Number(number) => Some(Value::from_number(number)),
        TypedElement::BigInt(value) => {
            let id = vm.heap.alloc_bigint(num_bigint::BigInt::from(value));
            Some(Value::from_bigint(id))
        }
        TypedElement::BigUint(value) => {
            let id = vm.heap.alloc_bigint(num_bigint::BigInt::from(value));
            Some(Value::from_bigint(id))
        }
    }
}
fn to_bigint_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<num_bigint::BigInt, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = (|| {
        let mut primitive = value;
        if primitive.is_object() {
            for name in ["valueOf", "toString"] {
                let atom = vm.atoms.intern(name);
                let method = get_property(vm, host, primitive, atom)?;
                if is_callable(vm, method) {
                    vm.root_temp(method);
                    let next = vm.call_value(method, primitive, &[], host)?;
                    if !next.is_object() {
                        vm.root_temp(next);
                        primitive = next;
                        break;
                    }
                }
            }
        }
        if let Some(id) = primitive.as_bigint() {
            return vm
                .heap
                .bigint(id)
                .cloned()
                .ok_or_else(|| type_error("invalid BigInt"));
        }
        if let Some(flag) = primitive.as_bool() {
            return Ok(num_bigint::BigInt::from(i32::from(flag)));
        }
        if let Some(id) = primitive.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(id);
            return crate::builtins::bigint_ops::from_str_ecma(&text)
                .ok_or_else(|| JsError::new(ErrorKind::SyntaxError, "invalid BigInt string"));
        }
        Err(type_error("cannot convert value to BigInt"))
    })();
    vm.exit_roots(base);
    result
}
pub(crate) fn typed_array_set_numeric(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    index: f64,
    value: Value,
) -> Result<bool, JsError> {
    use crate::builtins::typed_array_ops::{TypedArrayKind, TypedElement};
    let Some(view) = typed_view(vm, id) else {
        return Ok(false);
    };
    let Some(kind) = TypedArrayKind::from_code(view.kind) else {
        return Ok(false);
    };
    let element = if kind.is_bigint() {
        let big = to_bigint_set(vm, host, value)?;
        let raw = crate::builtins::bigint_ops::as_uint_n(64, &big)
            .map(|masked| masked.to_u64_digits().1.first().copied().unwrap_or(0))
            .unwrap_or(0);
        if kind == TypedArrayKind::BigInt64 {
            TypedElement::BigInt(raw as i64)
        } else {
            TypedElement::BigUint(raw)
        }
    } else {
        TypedElement::Number(super::ops::to_number(vm, host, value)?)
    };
    if !typed_numeric_index_valid(vm, id, index) {
        return Ok(true);
    }
    let Some(view) = typed_view(vm, id) else {
        return Ok(true);
    };
    let Some(buffer) = view.buffer else {
        return Ok(true);
    };
    let header = vm.heap.header(buffer);
    if header.kind != ObjectKind::ArrayBuffer {
        return Ok(true);
    }
    let Some(data) = vm.heap.array_buffers.get_raw_mut(header.payload as u32) else {
        return Ok(true);
    };
    crate::builtins::typed_array_ops::set_elem(data, &view, index as u32, element)?;
    Ok(true)
}
fn get_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    index: u32,
) -> Result<Value, JsError> {
    if recv.is_nullish() {
        return Err(nullish_error(recv, &index.to_string(), false));
    }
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
    }
    if let Some(id) = recv.as_string() {
        let length = vm.heap.strings.len(id);
        if index < length {
            return Ok(crate::builtins::object::str_idx(vm, id, index));
        }
    }
    let atom = vm.atoms.intern(&index.to_string());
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
    if target.is_nullish() {
        let label = super::reflect_api::nullish_key_label(vm, key);
        return Err(nullish_error(target, &label, true));
    }
    if let Some(index) = index_of_key(vm, key) {
        return set_index(vm, host, target, index, value, strict);
    }
    let atom = super::ops::value_to_atom(vm, host, key)?;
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
    if target.is_nullish() {
        return Err(nullish_error(target, &index.to_string(), true));
    }
    let Some(id) = target.as_object() else {
        if strict {
            return Err(type_error("cannot create property on primitive value"));
        }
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
    if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
        let atom = vm.atoms.intern(&index.to_string());
        let allowed = crate::builtins::proxy::proxy_set(vm, host, id, atom, value, target)?;
        if !allowed && strict {
            return Err(type_error("proxy set trap returned false"));
        }
        return Ok(allowed);
    }
    if header.kind == ObjectKind::TypedArray && is_integer_indexed(vm, id) {
        return typed_array_set_numeric(vm, host, id, f64::from(index), value);
    }
    set_ordinary_index(vm, host, id, target, index, value, strict)
}
fn set_ordinary_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    recv: Value,
    index: u32,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if let Some(elements_id) = header.elements
        && vm
            .heap
            .elements
            .get_elem(elements_id, index)
            .is_some_and(|current| !current.is_empty())
    {
        if header.flags & crate::heap::FLAG_FROZEN != 0 {
            if strict {
                return Err(type_error("Cannot assign to read only property"));
            }
            return Ok(false);
        }
        if let Some(kind) = vm.heap.elements.get_mut(elements_id) {
            kind.set(index, value);
            bump_proto_if_needed(vm, id);
        }
        return Ok(true);
    }
    let atom = vm.atoms.intern(&index.to_string());
    if own_read_only(vm, id, atom) {
        if strict {
            return Err(type_error("Cannot assign to read only property"));
        }
        return Ok(false);
    }
    if try_set_own(vm, host, id, recv, atom, value, strict)? {
        return Ok(true);
    }
    match set_on_proto(vm, host, id, recv, atom, value, strict)? {
        Inherited::Handled => return Ok(true),
        Inherited::Refused => return Ok(false),
        Inherited::Absent => {}
    }
    let header = vm.heap.header(id);
    if !header.is_extensible() {
        if strict {
            return Err(type_error("cannot add element to non-extensible object"));
        }
        return Ok(false);
    }
    if let Some(elements_id) = header.elements
        && vm.heap.elements.set_elem(elements_id, index, value)
    {
        bump_proto_if_needed(vm, id);
        return Ok(true);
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
/// Reads a `super` property starting at `start` with `recv` as the receiver.
pub(crate) fn get_super_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    start: ObjectId,
    recv: Value,
    atom: Atom,
) -> Result<Value, JsError> {
    let mut current = start;
    while let Some(step) = get_on_object(vm, host, current, recv, atom)? {
        if let Some(value) = step.0 {
            return Ok(value);
        }
        let Some(proto) = step.1 else {
            break;
        };
        current = proto;
    }
    Ok(Value::UNDEFINED)
}
pub(crate) fn copy_data_properties(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dest: Value,
    source: Value,
    excluded: Option<Value>,
) -> Result<(), JsError> {
    use crate::builtins::reflect::{is_proxy, object_get_own_descriptor, object_own_keys};
    let excluded = excluded.and_then(Value::as_object);
    let Some(dest_id) = dest.as_object() else {
        return Err(type_error("not an object"));
    };
    let flags = PropertyFlags::DEFAULT;
    if let Some(text) = source.as_string() {
        let len = vm.heap.strings.len(text);
        vm.charge_work(u64::from(len) * 8)?;
        for index in 0..len {
            let atom = vm.atoms.intern(&index.to_string());
            if spread::excludes(vm, excluded, atom) {
                continue;
            }
            let value = Value::from_string(vm.heap.strings.slice(text, index, 1));
            define_data_property(vm, host, dest_id, atom, value, flags)?;
        }
        return Ok(());
    }
    let Some(id) = source.as_object() else {
        return Ok(());
    };
    if excluded.is_none() && spread::copy_plain(vm, dest_id, id) {
        return Ok(());
    }
    let exotic = is_proxy(vm, id) || vm.heap.header(id).kind == ObjectKind::Host;
    crate::builtins::with_roots(vm, |vm| {
        let keys = object_own_keys(vm, host, source)?;
        for &key in &keys {
            vm.root_temp(key);
        }
        // A getter may delete a later key or change its enumerability.
        // Only the list of keys is a snapshot, not their descriptors.
        for key in keys {
            let atom = super::ops::value_to_atom(vm, host, key)?;
            if spread::excludes(vm, excluded, atom) {
                continue;
            }
            let Some(desc) = object_get_own_descriptor(vm, host, source, atom)? else {
                continue;
            };
            if desc.enumerable != Some(true) {
                continue;
            }
            let value = if exotic || desc.is_accessor() {
                get_property(vm, host, source, atom)?
            } else {
                desc.value.unwrap_or(Value::UNDEFINED)
            };
            define_data_property(vm, host, dest_id, atom, value, flags)?;
        }
        Ok(())
    })
}
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::error::ErrorKind;
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).expect("eval")
    }
    fn eval_cases(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
    #[test]
    fn read_only_property_assignments_are_rejected() {
        assert_eq!(
            eval(r#"(() => { Math.abs.name = "x"; return Math.abs.name; })()"#),
            "abs"
        );
        let error = crate::eval_fresh(r#""use strict"; Math.abs.name = "x";"#).expect_err("strict");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(error.message, "Cannot assign to read only property");
        eval_cases(&[
            (r#"(() => { const o = {}; Object.defineProperty(o, "x", { value: 1, writable: false, configurable: true }); o.x = 2; return o.x; })()"#, "1"),
            (r#"(() => { const o = { a: 1 }; o.a = 2; return o.a; })()"#, "2"),
        ]);
    }
    #[test]
    fn object_spread_reads_each_proxy_key_before_the_next() {
        let source = r#"(() => { const log = []; const p = new Proxy({ a: 1, b: 2 }, { get(t, k, r) { log.push("get:" + String(k)); return Reflect.get(t, k, r); }, ownKeys(t) { log.push("ownKeys"); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { log.push("gopd:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); } }); const copy = { ...p }; return [copy.a, copy.b, log.join()].join("|"); })()"#;
        assert_eq!(eval(source), "1|2|ownKeys,gopd:a,get:a,gopd:b,get:b");
    }
    #[test]
    fn typed_array_bigint_elements_round_trip() {
        let source = r#"(() => { const a = new BigInt64Array([1n, -1n, 2n ** 63n - 1n, 2n ** 64n + 5n]); const b = new BigUint64Array([-1n, 0n, 2n ** 64n + 3n]); return [Array.from(a).join(), Array.from(b).join()].join("|"); })()"#;
        assert_eq!(eval(source), "1,-1,9223372036854775807,5|18446744073709551615,0,3");
    }
    #[test]
    fn nullish_property_and_element_access_throws_type_error() {
        for (source, message) in [
            ("null.x", "cannot read properties of null (reading 'x')"),
            ("undefined.x", "cannot read properties of undefined (reading 'x')"),
            ("null[0]", "cannot read properties of null (reading '0')"),
            ("undefined[0]", "cannot read properties of undefined (reading '0')"),
            ("null.x = 1", "cannot set properties of null (setting 'x')"),
            ("undefined[0] = 1", "cannot set properties of undefined (setting '0')"),
            ("(() => { const x = null; x['k'] = 1; })()", "cannot set properties of null (setting 'k')"),
        ] {
            let error = crate::eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
            assert_eq!(error.message, message, "{source}");
        }
        assert_eq!(
            eval(r#"(() => { const grab = (f) => { try { return f(); } catch (e) { return String(e); } }; return grab(() => { const x = null; x["k"] = 1; }); })()"#),
            "TypeError: cannot set properties of null (setting 'k')",
        );
    }
    #[test]
    fn optional_chaining_and_primitive_access_still_work() {
        eval_cases(&[
            (r#"(() => { const a = null?.x; const b = undefined?.x; const c = null?.[0]; const d = undefined?.[0]; return [a === undefined, b === undefined, c === undefined, d === undefined].join(); })()"#, "true,true,true,true"),
            (r#""abc".length"#, "3"),
            ("(1).toString()", "1"),
            ("(42).toFixed(1)", "42.0"),
            ("typeof true.toString", "function"),
            (r#"Symbol("s").description"#, "s"),
            ("(1n).toString()", "1"),
        ]);
    }
    #[test]
    fn non_constructible_natives_reject_new() {
        assert_eq!(eval(r#"(() => { try { new Math.abs(); return "none"; } catch (e) { return e.name; } })()"#), "TypeError");
        assert_eq!(eval("new Array(2).length"), "2");
    }
    #[test]
    fn functions_without_a_prototype_keep_one_that_is_assigned() {
        eval_cases(&[
            (r#"(() => { const f = () => {}; f.prototype = 5; return [f.prototype, "prototype" in f, Object.keys(f)].join(); })()"#, "5,true,prototype"),
            (r#"(() => { const { m } = { m() {} }; m.prototype = { a: 1 }; return m.prototype.a; })()"#, "1"),
            (r#"(() => { const b = (function () {}).bind(); Object.defineProperty(b, "prototype", { get: () => 9 }); return b.prototype; })()"#, "9"),
            (r#"[(() => 1).prototype, "prototype" in (() => 1), (function () {}).bind().prototype, "prototype" in function () {}].join()"#, ",false,,true"),
        ]);
    }
    #[test]
    fn delete_dense_element_leaves_a_hole() {
        eval_cases(&[
            (r#"(() => { const a = [1, 2]; const ok = delete a[0]; return [ok, 0 in a, 1 in a, a[0] === undefined, a[1], a.length].join(); })()"#, "true,false,true,true,2,2"),
            (r#"(() => { const a = [1.5, 2.5]; const ok = delete a[1]; return [ok, 0 in a, 1 in a, a[0], a.length].join(); })()"#, "true,true,false,1.5,2"),
            (r#"(() => { const a = [1, 2]; const ok = delete a["0"]; return [ok, 0 in a, a[1]].join(); })()"#, "true,false,2"),
            (r#"(() => { const a = [1, 2]; const ok = delete a[5]; return [ok, a.length, 5 in a].join(); })()"#, "true,2,false"),
            (r#"(() => { const a = [1, 2]; Object.freeze(a); return [delete a[0], 0 in a, a[0]].join(); })()"#, "false,true,1"),
        ]);
    }
    #[test]
    fn extending_array_length_creates_holes() {
        eval_cases(&[
            (r#"(() => { const b = [1]; b.length = 3; return [b.length, 0 in b, 1 in b, 2 in b, b[0], b[1] === undefined].join(); })()"#, "3,true,false,false,1,true"),
            (r#"(() => { const b = [1.5]; b.length = 2; return [b.length, 1 in b, b[0], b[1] === undefined].join(); })()"#, "2,false,1.5,true"),
            (r#"(() => { const b = []; b.length = 2; return [b.length, 0 in b, 1 in b, b[0] === undefined].join(); })()"#, "2,false,false,true"),
            (r#"(() => { const b = [1, 2, 3]; b.length = 1; return [b.length, 0 in b, 1 in b, b[0]].join(); })()"#, "1,true,false,1"),
        ]);
        let error = crate::eval_fresh("[1].length = 4294967296;").expect_err("too large");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }
    #[test]
    fn delete_index_removes_named_properties() {
        eval_cases(&[
            (r#"(() => { const o = {}; Object.defineProperty(o, "0", { value: 7, writable: true, enumerable: true, configurable: true }); const ok = delete o[0]; return [ok, 0 in o, o[0] === undefined].join(); })()"#, "true,false,true"),
            (r#"(() => { const o = {}; Object.defineProperty(o, "0", { value: 7, writable: true, enumerable: true, configurable: false }); const ok = delete o[0]; return [ok, 0 in o, o[0]].join(); })()"#, "false,true,7"),
            (r#"(() => { const o = { a: 1 }; return [delete o.a, "a" in o, delete o.missing].join(); })()"#, "true,false,true"),
        ]);
    }
    #[test]
    fn strict_delete_of_non_configurable_property_throws() {
        let error = crate::eval_fresh(r#""use strict"; delete Boolean.prototype;"#).expect_err("strict");
        assert_eq!(error.kind, ErrorKind::TypeError);
        let sloppy = crate::eval_fresh(r#"(() => { const ok = delete Boolean.prototype; return [ok, typeof Boolean.prototype].join(); })()"#).expect("sloppy");
        assert_eq!(sloppy, "false,object");
        assert_eq!(eval(r#""use strict"; (() => { const o = { a: 1 }; return delete o.a; })()"#), "true");
        let array_length = crate::eval_fresh(r#""use strict"; delete [].length;"#).expect_err("length");
        assert_eq!(array_length.kind, ErrorKind::TypeError);
    }
    #[test]
    fn for_in_keys_are_strings() {
        eval_cases(&[
            (r#"(() => { const keys = []; for (const k in [10, 20]) keys.push(typeof k + ":" + k); return keys.join(); })()"#, "string:0,string:1"),
            (r#"(() => { const keys = []; for (const k in { a: 1 }) keys.push(typeof k + ":" + k); return keys.join(); })()"#, "string:a"),
            (r#"(() => { const a = [1, 2, 3]; delete a[0]; const keys = []; for (const k in a) keys.push(typeof k + ":" + k); return keys.join(); })()"#, "string:1,string:2"),
        ]);
    }
    #[test]
    fn callable_proxy_unwraps_target_recursively() {
        eval_cases(&[
            (r#"(() => { const target = function () { return { done: true }; }; const next = new Proxy(new Proxy(target, {}), {}); const iter = { next }; iter[Symbol.iterator] = function () { return iter; }; let count = 0; for (const item of iter) count++; return count; })()"#, "0"),
            (r#"(() => { const pair = Proxy.revocable(function () { return { done: true }; }, {}); pair.revoke(); const iter = { next: pair.proxy }; iter[Symbol.iterator] = function () { return iter; }; try { for (const item of iter) {} return "none"; } catch (e) { return e.name; } })()"#, "TypeError"),
            (r#"(() => { const iter = { next: new Proxy({}, {}) }; iter[Symbol.iterator] = function () { return iter; }; try { for (const item of iter) {} return "none"; } catch (e) { return e.name; } })()"#, "TypeError"),
        ]);
    }
    #[test]
    fn strict_primitive_receiver_assignment_throws_type_error() {
        for source in [
            r#"(() => { "use strict"; try { Symbol().x = 1; return "no"; } catch (e) { return e.name; } })()"#,
            r#"(() => { "use strict"; try { (1).x = 1; return "no"; } catch (e) { return e.name; } })()"#,
            r#"(() => { "use strict"; try { "a".x = 1; return "no"; } catch (e) { return e.name; } })()"#,
            r#"(() => { "use strict"; try { true.x = 1; return "no"; } catch (e) { return e.name; } })()"#,
            r#"(() => { "use strict"; try { Symbol()[0] = 1; return "no"; } catch (e) { return e.name; } })()"#,
        ] {
            assert_eq!(eval(source), "TypeError", "{source}");
        }
        eval_cases(&[
            (r#"(() => { Symbol().x = 1; (1).x = 2; "a".x = 3; true.x = 4; return "ok"; })()"#, "ok"),
            (r#"(() => { const o = {}; o.x = 1; return o.x; })()"#, "1"),
        ]);
    }
    #[test]
    fn typed_array_canonical_numeric_index_follows_exotic_rules() {
        let source = r#"(() => { const ta = new Uint8Array([7, 8]); const proto = Object.getPrototypeOf(ta); Object.defineProperty(proto, "-1", { get() { throw new Error("proto get"); }, configurable: true }); let coerced = 0; try { ta["5"] = { valueOf() { coerced++; throw new Error("convert"); } }; } catch (_) {} const r = [ta["-1"] === undefined, ta["1.5"] === undefined, ta["NaN"] === undefined, ta["Infinity"] === undefined, ta["5"] === undefined, "-1" in ta, "1.5" in ta, "0" in ta, "5" in ta, delete ta["-1"], delete ta["0"], ta.length]; ta[-1] = 5; r.push(ta.hasOwnProperty("-1"), coerced, ta[0]); ta[0] = 9; r.push(ta[0], ta["0"]); ta["1.0"] = 3; r.push(ta["1.0"]); delete proto["-1"]; return r.join(); })()"#;
        assert_eq!(eval(source), "true,true,true,true,true,false,false,true,false,true,false,2,false,1,7,9,9,3");
    }
    #[test]
    fn array_string_index_assignment_updates_dense_elements() {
        let source = r#"(() => { const a = [1, 2]; a["0"] = 9; a["4"] = 5; const r = [a[0], a["0"], a.length, Object.keys(a).join()]; const o = {}; o["0"] = "named"; r.push(o["0"], a["x"] = 3, a.x); return r.join(); })()"#;
        assert_eq!(eval(source), "9,9,5,0,1,4,named,3,3");
    }
}
