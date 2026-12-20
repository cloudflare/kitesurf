// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol records and cached for-in enumerators.

use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, StringId, Value};

use super::{Vm, ops, property};

/// One live iterator record identified by an internal integer token.
#[derive(Clone)]
pub(crate) enum IteratorState {
    Array { target: ObjectId, index: u32 },
    String { id: StringId, index: u32 },
    Keys { keys: Vec<Value>, index: u32 },
    Done,
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

fn push_state(vm: &mut Vm, state: IteratorState) -> Value {
    let index = vm.iterators.len() as i32;
    vm.iterators.push(Some(state));
    Value::from_i32(index)
}

fn token_index(token: Value) -> Option<usize> {
    token.as_i32().and_then(|index| usize::try_from(index).ok())
}

fn state_at_mut(vm: &mut Vm, token: Value) -> Option<&mut IteratorState> {
    let index = token_index(token)?;
    vm.iterators.get_mut(index)?.as_mut()
}

/// Creates an iterator over arrays, strings, or object keys.
pub(crate) fn get_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    instr_pc: u32,
) -> Result<Value, JsError> {
    if let Some(id) = source.as_string() {
        return Ok(push_state(vm, IteratorState::String { id, index: 0 }));
    }
    let Some(id) = source.as_object() else {
        return Err(type_error("value is not iterable"));
    };
    let header = vm.heap.header(id);
    if header.kind == crate::heap::ObjectKind::Array || header.elements.is_some() {
        return Ok(push_state(
            vm,
            IteratorState::Array {
                target: id,
                index: 0,
            },
        ));
    }
    let keys = property::own_enumerable_keys(vm, host, source)?;
    let _ = instr_pc;
    Ok(push_state(vm, IteratorState::Keys { keys, index: 0 }))
}

/// Starts a for-in enumerator over own and inherited enumerable keys.
pub(crate) fn for_in_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    _instr_pc: u32,
) -> Result<Value, JsError> {
    let mut keys = property::own_enumerable_keys(vm, host, source)?;
    if let Some(id) = source.as_object() {
        let mut current = vm.heap.header(id).proto;
        while let Some(proto) = current {
            let inherited = property::own_enumerable_keys(vm, host, Value::from_object(proto))?;
            keys.extend(inherited);
            current = vm.heap.header(proto).proto;
        }
    }
    Ok(push_state(vm, IteratorState::Keys { keys, index: 0 }))
}

/// Advances an iterator, returning `(value, done)`.
pub(crate) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    token: Value,
) -> Result<(Value, bool), JsError> {
    let Some(state) = state_at_mut(vm, token) else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "invalid iterator token",
        ));
    };
    match state {
        IteratorState::Done => Ok((Value::UNDEFINED, true)),
        IteratorState::Array { target, index } => {
            let target = *target;
            let mut cursor = *index;
            let length = property::array_length(vm, target);
            while cursor < length {
                let key = Value::from_i32(cursor as i32);
                let value = property::get_element(vm, host, Value::from_object(target), key)?;
                cursor += 1;
                let is_hole = vm
                    .heap
                    .header(target)
                    .elements
                    .and_then(|elements| vm.heap.elements.get_elem(elements, cursor - 1))
                    .is_some_and(|value| value.is_empty());
                if is_hole {
                    continue;
                }
                if let Some(IteratorState::Array { index, .. }) = state_at_mut(vm, token) {
                    *index = cursor;
                }
                return Ok((value, false));
            }
            finish_state(vm, token);
            Ok((Value::UNDEFINED, true))
        }
        IteratorState::String { id, index } => {
            let id = *id;
            let cursor = *index;
            let length = vm.heap.strings.len(id);
            if cursor >= length {
                finish_state(vm, token);
                return Ok((Value::UNDEFINED, true));
            }
            let units = vm.heap.strings.code_units(id);
            let unit = units.get(cursor as usize).copied().unwrap_or(0);
            let text_id = if unit <= 0xFF {
                vm.heap.strings.intern_latin1(&[unit as u8])
            } else {
                vm.heap.strings.intern_utf16(&[unit])
            };
            if let Some(IteratorState::String { index, .. }) = state_at_mut(vm, token) {
                *index = cursor + 1;
            }
            Ok((Value::from_string(text_id), false))
        }
        IteratorState::Keys { keys, index } => {
            let cursor = *index;
            let Some(&value) = keys.get(cursor as usize) else {
                finish_state(vm, token);
                return Ok((Value::UNDEFINED, true));
            };
            if let Some(IteratorState::Keys { index, .. }) = state_at_mut(vm, token) {
                *index = cursor + 1;
            }
            Ok((value, false))
        }
    }
}

fn finish_state(vm: &mut Vm, token: Value) {
    if let Some(state) = state_at_mut(vm, token) {
        *state = IteratorState::Done;
    }
}

/// Marks an iterator token closed.
pub(crate) fn iter_close(vm: &mut Vm, token: Value) {
    if let Some(index) = token_index(token)
        && let Some(slot) = vm.iterators.get_mut(index)
    {
        *slot = Some(IteratorState::Done);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct IterSite {
    pub base: usize,
    pub val_reg: u8,
    pub iter_reg: u8,
    pub payload: u32,
    pub instr_pc: u32,
}

pub(crate) fn iter_next_register(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: IterSite,
    pc: &mut u32,
) -> Result<(), JsError> {
    let token = vm
        .regs
        .get(site.base + usize::from(site.iter_reg))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let (value, done) = iter_next(vm, host, token)?;
    if done {
        *pc = (i64::from(site.instr_pc) + 2 + super::sign_extend_24(site.payload)) as u32;
    } else if let Some(slot) = vm.regs.get_mut(site.base + usize::from(site.val_reg)) {
        *slot = value;
    }
    Ok(())
}

pub(crate) fn collect_window_values(vm: &Vm, base: usize, start: u8, count: u8) -> Vec<Value> {
    let mut values = Vec::with_capacity(usize::from(count));
    for offset in 0..usize::from(count) {
        let index = usize::from(start).saturating_add(offset);
        let value = vm
            .regs
            .get(base + index)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        values.push(value);
    }
    values
}

fn flatten_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    let length = property::array_length(vm, id);
    for index in 0..length {
        let key = Value::from_i32(index as i32);
        if let Some(elements) = header.elements
            && let Some(element) = vm.heap.elements.get_elem(elements, index)
            && element.is_empty()
        {
            continue;
        }
        out.push(property::get_element(vm, host, value, key)?);
    }
    Ok(())
}

pub(crate) fn flatten_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: Vec<Value>,
) -> Result<Vec<Value>, JsError> {
    let mut out = Vec::new();
    for value in values {
        if let Some(id) = value.as_string() {
            let units = vm.heap.strings.code_units(id);
            for unit in units {
                let string_id = if unit <= 0xFF {
                    vm.heap.strings.intern_latin1(&[unit as u8])
                } else {
                    vm.heap.strings.intern_utf16(&[unit])
                };
                out.push(Value::from_string(string_id));
            }
            continue;
        }
        let array_id = value
            .as_object()
            .filter(|id| vm.heap.header(*id).kind == ObjectKind::Array);
        if let Some(id) = array_id {
            flatten_array(vm, host, value, id, &mut out)?;
            continue;
        }
        out.push(value);
    }
    Ok(out)
}

pub(crate) fn spread_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Vec<Value>, JsError> {
    let values = collect_window_values(vm, base, start, count);
    flatten_values(vm, host, values)
}

pub(crate) fn array_from_values(vm: &mut Vm, values: &[Value]) -> Value {
    let mut kind = ElementsKind::Empty;
    for (index, &value) in values.iter().enumerate() {
        kind.set(index as u32, value);
    }
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    let base_roots = vm.enter_roots();
    let object = vm.heap.alloc_object(SlabClass::Class0, header);
    vm.root_temp(Value::from_object(object));
    let elements = if values.is_empty() {
        vm.heap.alloc_elements(ElementsKind::Empty)
    } else {
        vm.heap.alloc_elements(kind)
    };
    let mut patched = vm.heap.header(object);
    patched.elements = Some(elements);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base_roots);
    Value::from_object(object)
}

pub(crate) fn template_concat_values(vm: &mut Vm, values: Vec<Value>) -> Result<Value, JsError> {
    let mut result: Option<StringId> = None;
    for value in values {
        let text = ops::to_string_value(vm, value)?;
        let Some(id) = text.as_string() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "string conversion failed",
            ));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.rope(left, id),
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}
