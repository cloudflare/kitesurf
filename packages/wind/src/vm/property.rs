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
use super::property_cold::{get_on_object, get_primitive_property, set_on_proto, try_set_own};

pub(crate) use super::property_cold::{define_accessor_property, define_data_property, delete_index};
pub use super::property_cold::{delete_property, get_own_property_desc, own_enumerable_keys};

pub(crate) fn type_error(message: &str) -> JsError {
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

pub(crate) fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Proxy {
        return vm
            .heap
            .proxies
            .get_raw(header.payload as u32)
            .is_some_and(|data| !data.revoked && is_callable(vm, data.target));
    }
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & crate::heap::FLAG_CALLABLE != 0)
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
    if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
        let allowed = crate::builtins::proxy::proxy_set(vm, host, id, atom, value, target)?;
        if !allowed && strict {
            return Err(type_error("proxy set trap returned false"));
        }
        return Ok(allowed);
    }
    if header.kind == ObjectKind::Array && atom_text_is(vm, atom, "length") {
        return set_array_length(vm, id, value);
    }
    if own_read_only(vm, id, atom) {
        if strict {
            return Err(type_error("Cannot assign to read only property"));
        }
        return Ok(false);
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

pub(crate) fn index_of_key(vm: &Vm, key: Value) -> Option<u32> {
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
pub(crate) fn typed_view(vm: &Vm, id: ObjectId) -> Option<crate::heap::TypedArrayData> {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::TypedArray {
        return None;
    }
    vm.heap.typed_arrays.get_raw(payload).copied()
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
    if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
        let atom = vm.atoms.intern(&index.to_string());
        let allowed = crate::builtins::proxy::proxy_set(vm, host, id, atom, value, target)?;
        if !allowed && strict {
            return Err(type_error("proxy set trap returned false"));
        }
        return Ok(allowed);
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

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).expect("eval")
    }

    #[test]
    fn read_only_property_assignments_are_rejected() {
        assert_eq!(
            eval(r#"(() => { Math.abs.name = "x"; return Math.abs.name; })()"#),
            "abs"
        );
        let error = crate::eval_fresh(r#""use strict"; Math.abs.name = "x";"#)
            .expect_err("strict assignment throws");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(error.message, "Cannot assign to read only property");
        let configurable = r#"(() => {
          const o = {};
          Object.defineProperty(o, "x", { value: 1, writable: false, configurable: true });
          o.x = 2;
          return o.x;
        })()"#;
        assert_eq!(eval(configurable), "1");
        assert_eq!(
            eval(r#"(() => { const o = { a: 1 }; o.a = 2; return o.a; })()"#),
            "2"
        );
    }

    #[test]
    fn non_constructible_natives_reject_new() {
        assert_eq!(
            eval(
                r#"(() => { try { new Math.abs(); return "none"; } catch (e) { return e.name; } })()"#
            ),
            "TypeError"
        );
        assert_eq!(eval("new Array(2).length"), "2");
    }

    #[test]
    fn callable_proxy_unwraps_target_recursively() {
        let nested = r#"(() => {
          const target = function () { return { done: true }; };
          const next = new Proxy(new Proxy(target, {}), {});
          const iter = { next };
          iter[Symbol.iterator] = function () { return iter; };
          let count = 0;
          for (const item of iter) count++;
          return count;
        })()"#;
        assert_eq!(eval(nested), "0");
        let revoked = r#"(() => {
          const pair = Proxy.revocable(function () { return { done: true }; }, {});
          pair.revoke();
          const iter = { next: pair.proxy };
          iter[Symbol.iterator] = function () { return iter; };
          try { for (const item of iter) {} return "none"; } catch (e) { return e.name; }
        })()"#;
        assert_eq!(eval(revoked), "TypeError");
        let non_callable = r#"(() => {
          const iter = { next: new Proxy({}, {}) };
          iter[Symbol.iterator] = function () { return iter; };
          try { for (const item of iter) {} return "none"; } catch (e) { return e.name; }
        })()"#;
        assert_eq!(eval(non_callable), "TypeError");
    }
}
