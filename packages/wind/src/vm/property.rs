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
#[cfg(test)]
mod assignment_tests;
use super::inherited_set::{Inherited, set_on_proto};
use super::property_cold::{atom_index, get_on_object, get_primitive_property, try_set_own};
pub(crate) use super::property_cold::{define_accessor_property, define_data_property, delete_index};
pub use super::property_cold::{delete_property, get_own_property_desc, own_enumerable_keys};
pub(crate) fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}
use super::property_errors;
use super::reflect_api::nullish_error;
pub(crate) fn atom_key_value(vm: &mut Vm, atom: Atom) -> Value {
    if let Some(symbol) = atom.symbol_id() {
        return Value::from_symbol(symbol);
    }
    let id = if let Some(id) = crate::heap::key_string(&vm.heap.key_strings, atom) {
        crate::heap::set_key_string(&mut vm.heap.key_strings, atom, id);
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
pub(super) fn find_hidden(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
) -> Result<Option<ObjectId>, JsError> {
    let mut cur = Some(id);
    while let Some(o) = cur {
        let h = vm.heap.header(o);
        if h.kind == ObjectKind::Proxy {
            let Some(p) = vm.heap.proxies.get_raw(h.payload as u32) else {
                return Ok(None);
            };
            if p.revoked {
                return Ok(None);
            }
            cur = p.target.as_object();
            continue;
        }
        if own_private(vm, o, atom).is_some() {
            return Ok(Some(o));
        }
        cur = h.proto;
    }
    Ok(None)
}
pub(crate) fn read_own_slot(vm: &Vm, id: ObjectId, header: ObjHeader, offset: u16) -> Value {
    if offset < u16::from(header.inline_cap) {
        return vm.heap.inline_value(id, offset as u8);
    }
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
pub(crate) fn typed_numeric_index_valid(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    index: f64,
) -> bool {
    if !index.is_finite()
        || (index == 0.0 && index.is_sign_negative())
        || index < 0.0
        || index > f64::from(u32::MAX)
    {
        return false;
    }
    let Some(view) = typed_view(vm, id) else {
        return false;
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return false;
    }
    let Some(buffer) = view.buffer else {
        return false;
    };
    if vm.heap.header(buffer).kind != ObjectKind::ArrayBuffer {
        return false;
    }
    if crate::builtins::typed_array::view::external_buffer_handle(vm, buffer).is_some() {
        crate::builtins::typed_array::view::sync_external_buffer(vm, host, buffer);
    }
    let Some(view) = typed_view(vm, id) else {
        return false;
    };
    if index >= f64::from(view.length) {
        return false;
    }
    let header = vm.heap.header(buffer);
    let Some(data) = vm.heap.array_buffers.get_raw(header.payload as u32) else {
        return false;
    };
    !data.is_detached()
        && crate::builtins::typed_array_ops::TypedArrayKind::from_code(view.kind).is_some_and(
            |kind| {
                let size = u64::from(kind.elem_size());
                u64::from(view.byte_offset) + u64::from(view.length) * size
                    <= crate::builtins::typed_array::view::buffer_byte_len(vm, buffer) as u64
            },
        )
}
/// Whether `global` inherits from a page's window and does not hold `atom` itself.
pub(crate) fn is_window_backed(vm: &Vm, global: ObjectId, atom: Atom) -> bool {
    let proto = vm.heap.header(global).proto;
    proto.is_some_and(|proto| vm.heap.header(proto).kind == ObjectKind::Host)
        && own_private(vm, global, atom).is_none()
}
fn own_read_only(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(atom).copied())
    }
    vm.heap
        .shapes
        .lookup(header.shape, atom)
}
pub(crate) fn write_own_slot(
    vm: &mut Vm,
    id: ObjectId,
    offset: u16,
    value: Value,
) -> Result<(), JsError> {
        vm.heap.set_inline_value(id, offset as u8, value);
        return Ok(());
    };
    }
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
    }
    let Some(id) = target.as_object() else {
        return super::inherited_set::set_on_primitive(vm, host, target, atom, value, strict);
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
            return Err(property_errors::refused_by_proxy(vm, "set", atom));
        }
        return Ok(allowed);
    }
    if header.kind == ObjectKind::TypedArray
        && is_integer_indexed(vm, id)
        && let Some(index) = canonical_numeric_index(vm, atom)
    {
        let written = typed_array_set_numeric(vm, host, id, index, value)?;
        if !written && strict {
            return Err(property_errors::read_only(vm, target, atom));
        }
        return Ok(written);
    }
        let wrote = array_set_length::set_array_length(vm, host, id, value)?;
        if !wrote && strict {
            return Err(property_errors::read_only(vm, target, atom));
        }
        return Ok(wrote);
    }
    if header.kind != ObjectKind::TypedArray
        && (header.kind == ObjectKind::Array
            || header.kind == ObjectKind::Arguments
            || header.elements.is_some())
        && let Some(index) = atom_index(vm, atom)
    {
        return set_ordinary_index(vm, host, id, target, index, value, strict);
    }
    let header = super::observe_closure_meta(vm, id, header, atom)?;
    if own_read_only(vm, id, atom) {
        if strict {
            return Err(property_errors::read_only(vm, target, atom));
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
            return Err(property_errors::not_extensible(vm, atom));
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
    }
    let Some(mut current) = value.as_object() else {
            return Ok(true);
        }
        return Ok(false);
    };
    while let Some(id) = Some(current) {
        let header = super::observe_closure_meta(vm, id, vm.heap.header(id), atom)?;
        if header.kind == ObjectKind::Host {
            let base = vm.enter_roots();
            let key = atom_key_value(vm, atom);
            vm.root_temp(key);
            let result = host.host_has_prop(vm, header.host_handle(), key);
            vm.exit_roots(base);
            return result;
        }
        if super::property_cold::is_proxy_object(header) {
            return crate::builtins::proxy::proxy_has(vm, host, id, atom);
        }
        if header.kind == ObjectKind::Arguments
            && let Some(index) = super::property_cold::atom_index(vm, atom)
            && super::arguments::is_mapped(vm, current, index)
        {
            return Ok(true);
        }
        if header.kind == ObjectKind::TypedArray
            && is_integer_indexed(vm, current)
            && let Some(index) = canonical_numeric_index(vm, atom)
        {
            return Ok(typed_numeric_index_valid(vm, host, current, index));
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
/// The length of an array. Very long arrays keep it only in the dictionary, and an element written
/// past the end updates only the elements, so the larger one is current.
pub(crate) fn current_array_length(vm: &Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Value {
    let dict = (header.shape == ShapeId::DICT).then_some(header.aux);
    let stored = dict
        .and_then(|raw| vm.heap.dicts.get_raw(raw)?.get(atom)?.value.as_f64())
        .unwrap_or(0.0);
    Value::from_number(f64::from(array_length(vm, id)).max(stored))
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
    let atom = super::ops::value_to_atom(vm, host, key)?;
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
    typed_array_get_with_host(vm, &mut crate::DefaultHost, id, index)
}

pub(crate) fn typed_array_get_with_host(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    index: u32,
) -> Option<Value> {
    use crate::builtins::typed_array_ops::{read_element_bytes, TypedElement};
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return None;
    }
    let buffer = view.buffer?;
    let header = vm.heap.header(buffer);
    if header.kind != ObjectKind::ArrayBuffer {
        return None;
    }
    if crate::builtins::typed_array::view::external_buffer_handle(vm, buffer).is_some() {
        crate::builtins::typed_array::view::sync_external_buffer(vm, host, buffer);
    }
    let view = typed_view(vm, id)?;
    if view.kind == crate::realm::TYPED_DATA_VIEW || index >= view.length {
        return None;
    }
    let element = if let Some(handle) =
        crate::builtins::typed_array::view::external_buffer_handle(vm, buffer)
    {
        let kind = crate::builtins::typed_array_ops::TypedArrayKind::from_code(view.kind)?;
        let size = kind.elem_size() as usize;
        let start = view.byte_offset as usize + index as usize * size;
        let mut bytes = [0u8; 8];
        if !host.host_buffer_read(vm, handle, start as u32, &mut bytes[..size]) {
            return None;
        }
        read_element_bytes(view.kind, &bytes[..size])?
    } else {
    };
    match element {
        TypedElement::Number(number) => Some(Value::from_number(number)),
        TypedElement::BigInt(value) => {
            let id = vm.heap.alloc_bigint(crate::bigint::BigInt::from(value));
            Some(Value::from_bigint(id))
        }
        TypedElement::BigUint(value) => {
            let id = vm.heap.alloc_bigint(crate::bigint::BigInt::from(value));
            Some(Value::from_bigint(id))
        }
    }
}
fn to_bigint_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<crate::bigint::BigInt, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = (|| {
        let mut primitive = value;
        if primitive.is_object() {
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
            return Ok(crate::bigint::BigInt::from(i32::from(flag)));
        }
        if let Some(id) = primitive.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(id);
            return crate::builtins::bigint_ops::from_str_ecma_checked(vm, &text)?.ok_or_else(
                || crate::error::error(ErrorKind::SyntaxError, "invalid BigInt string"),
            );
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
    if let Some(buffer) = view.buffer
        && crate::builtins::typed_array::view::buffer_is_immutable(vm, buffer)
    {
        return Ok(false);
    }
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
    if !typed_numeric_index_valid(vm, host, id, index) {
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
    if let Some(handle) = crate::builtins::typed_array::view::external_buffer_handle(vm, buffer) {
        let size = kind.elem_size() as usize;
        let start = view.byte_offset as usize + index as usize * size;
        let mut bytes = [0u8; 8];
        if !crate::builtins::typed_array_ops::write_element_bytes(
            view.kind,
            element,
            &mut bytes[..size],
        ) {
            return Ok(true);
        }
        if !host.host_buffer_write(vm, handle, start as u32, &bytes[..size]) {
            return Ok(true);
        }
        return Ok(true);
    }
    Ok(true)
}
fn get_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    index: u32,
) -> Result<Value, JsError> {
    if recv.is_nullish() {
        return Err(nullish_error(
            recv,
            crate::atom::format_u32(index, &mut [0u8; 10]),
            false,
        ));
    }
    if let Some(id) = recv.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            return host.host_get_elem(vm, header.host_handle(), index);
        }
        if let Some(value) = read_own_index(vm, host, id, header, index) {
            return Ok(value);
        }
    }
    if let Some(id) = recv.as_string() {
        let length = vm.heap.strings.len(id);
        if index < length {
        }
    }
    let mut buf = [0u8; 10];
    let text = crate::atom::format_u32(index, &mut buf);
    let Some(atom) = vm.atoms.find_bytes(text.as_bytes()) else {
        return get_index_without_atom(vm, host, recv, index);
    };
    get_property(vm, host, recv, atom)
}
fn read_own_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    header: ObjHeader,
    index: u32,
) -> Option<Value> {
    if let Some(value) = super::arguments::read_mapped(vm, id, index) {
        return Some(value);
    }
    if let Some(value) = boxed_string::character(vm, id, index) {
        return Some(value);
    }
    if header.kind == ObjectKind::TypedArray {
        if let Some(value) = typed_array_get_with_host(vm, host, id, index) {
            return Some(value);
        }
        if typed_view(vm, id).is_some_and(|view| view.kind != crate::realm::TYPED_DATA_VIEW) {
            return Some(Value::UNDEFINED);
        }
    }
    if let Some(elements_id) = header.elements
        && let Some(value) = vm.heap.elements.get_elem(elements_id, index)
        && !value.is_empty()
    {
        return Some(value);
    }
    None
}
fn get_index_without_atom(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    recv: Value,
    index: u32,
) -> Result<Value, JsError> {
    let Some(mut cursor) = recv.as_object() else {
        let atom = vm.atoms.intern_u32(index);
        return get_property(vm, host, recv, atom);
    };
    loop {
        let header = vm.heap.header(cursor);
        if header.kind == ObjectKind::Host
            || header.kind == ObjectKind::Proxy
            || header.shape == ShapeId::PROXY
        {
            let atom = vm.atoms.intern_u32(index);
            return get_property(vm, host, recv, atom);
        }
        if let Some(value) = read_own_index(vm, host, cursor, header, index) {
            return Ok(value);
        }
        let Some(proto) = header.proto else {
            return Ok(Value::UNDEFINED);
        };
        cursor = proto;
    }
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
        return Err(nullish_error(
            target,
            crate::atom::format_u32(index, &mut [0u8; 10]),
            true,
        ));
    }
    let Some(id) = target.as_object() else {
        let atom = vm.atoms.intern_u32(index);
        return super::inherited_set::set_on_primitive(vm, host, target, atom, value, strict);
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
        let atom = vm.atoms.intern_u32(index);
        let allowed = crate::builtins::proxy::proxy_set(vm, host, id, atom, value, target)?;
        if !allowed && strict {
            return Err(property_errors::refused_by_proxy(vm, "set", atom));
        }
        return Ok(allowed);
    }
    if header.kind == ObjectKind::TypedArray && is_integer_indexed(vm, id) {
        let written = typed_array_set_numeric(vm, host, id, f64::from(index), value)?;
        if !written && strict {
            let atom = vm.atoms.intern_u32(index);
            return Err(property_errors::read_only(vm, target, atom));
        }
        return Ok(written);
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
    boxed_string::store_characters(vm, id)?;
    let header = vm.heap.header(id);
    if super::arguments::write_mapped(vm, id, index, value) {
        return Ok(true);
    }
    if let Some(elements_id) = header.elements
            .heap
            .elements
            .get_elem(elements_id, index)
    {
        if header.flags & crate::heap::FLAG_FROZEN != 0 {
            if strict {
                let atom = vm.atoms.intern_u32(index);
                return Err(property_errors::read_only(vm, recv, atom));
            }
            return Ok(false);
        }
        bump_proto_if_needed(vm, id);
        return Ok(true);
    }
    let atom = vm.atoms.intern_u32(index);
    if own_read_only(vm, id, atom) {
        if strict {
            return Err(property_errors::read_only(vm, recv, atom));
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
        if strict {
            return Err(property_errors::not_extensible(vm, atom));
        }
        return Ok(false);
    }
    }
    bump_proto_if_needed(vm, id);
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
) -> Result<(), JsError> {
    let Some(dest_id) = dest.as_object() else {
        return Err(type_error("not an object"));
    };
            let atom = vm.atoms.intern_u32(index);
        }
    let copied = if excluded.is_none() {
        spread::copy_plain(vm, dest_id, id)
    } else {
        spread::copy_plain_excluding(vm, dest_id, id, excluded)
    };
    if copied || spread::copy_listed(vm, host, dest_id, id, excluded)? {
            vm.root_temp(key);
                continue;
            }
        }
}
#[cfg(test)]
#[rustfmt::skip]
#[path = "property_tests.rs"]
mod tests;
