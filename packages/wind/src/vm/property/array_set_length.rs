// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_FROZEN, FLAG_SEALED, ObjHeader, SparseElements};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::super::MAX_DENSE_ARRAY_LEN;
use super::{array_length, bump_proto_if_needed};

fn attach_hole_elements(vm: &mut Vm, id: ObjectId, length: u32) {
    if length == 0 {
        return;
    }
    let kind = if length > MAX_DENSE_ARRAY_LEN {
        ElementsKind::Sparse(Box::new(SparseElements::with_len(length)))
    } else {
        ElementsKind::PackedValues(vec![Value::EMPTY; length as usize])
    };
    let holes = vm.heap.alloc_elements(kind);
    let mut header = vm.heap.header(id);
    header.elements = Some(holes);
    vm.heap.set_header(id, &header);
}

pub(super) fn set_array_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    raw: Value,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if !super::super::reflect_api::is_array_length_writable(vm, header) {
        return Ok(false);
    }
    let first = super::super::ops::to_number(vm, host, raw)?;
    let new_len = crate::builtins::number_ops::to_uint32(first);
    let second = super::super::ops::to_number(vm, host, raw)?;
    if f64::from(new_len) != second {
        return Err(JsError::new(ErrorKind::RangeError, "invalid array length"));
    }
    let header = vm.heap.header(id);
    if !super::super::reflect_api::is_array_length_writable(vm, header) {
        return Ok(false);
    }
    let length_atom = Atom::LENGTH;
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
    let current_len = array_length(vm, id).max(stored_len.max(0.0).min(f64::from(u32::MAX)) as u32);
    let mut final_len = new_len;
    let mut blocked = false;
    if new_len < current_len
        && let Some(stop) = array_shrink_stop(vm, header, current_len, new_len)
    {
        final_len = stop.saturating_add(1);
        blocked = true;
    }
    if header.shape == ShapeId::DICT {
        let aux = header.aux;
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(aux) {
            let flags = dict
                .get(length_atom)
                .map_or(PropertyFlags::WRITABLE, |e| e.flags);
            dict.insert(
                length_atom,
                flags,
                Value::from_number(f64::from(final_len)),
                Value::UNDEFINED,
            );
            if final_len <= current_len {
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
                for atom in remove {
                    dict.remove(atom);
                }
            }
        }
        bump_proto_if_needed(vm, id);
    } else if final_len > MAX_DENSE_ARRAY_LEN
        && let Some(elements_id) = vm.heap.own_elements(id)
        && let Some(mut kind) = vm.heap.elements.get_mut(elements_id)
        && !matches!(&*kind, ElementsKind::Sparse(_))
    {
        kind.make_sparse(final_len);
    }
    let Some(elements_id) = vm.heap.own_elements(id) else {
        attach_hole_elements(vm, id, final_len);
        bump_proto_if_needed(vm, id);
        return Ok(!blocked);
    };
    if final_len == 0
        && matches!(
            vm.heap.elements.get(elements_id),
            Some(
                ElementsKind::Empty | ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_)
            )
        )
    {
        vm.heap.release_empty_elements(id, elements_id);
        bump_proto_if_needed(vm, id);
        return Ok(!blocked);
    }
    let Some(mut kind) = vm.heap.elements.get_mut(elements_id) else {
        return Ok(!blocked);
    };
    resize_elements(&mut kind, final_len);
    drop(kind);
    bump_proto_if_needed(vm, id);
    Ok(!blocked)
}

fn resize_elements(kind: &mut ElementsKind, length: u32) {
    let len = length as usize;
    if matches!(
        kind,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_)
    ) {
        kind.materialize_vec();
    }
    if matches!(
        &*kind,
        ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_)
    ) && len > kind.len() as usize
    {
        if length <= MAX_DENSE_ARRAY_LEN {
            kind.promote_to_values();
            if let ElementsKind::PackedValues(values) = &mut *kind {
                values.resize(len, Value::EMPTY);
            }
        }
        return;
    }
    match kind {
        ElementsKind::PackedI32(data) => data.truncate(len),
        ElementsKind::PackedF64(data) => data.truncate(len),
        ElementsKind::PackedValues(data) if length <= MAX_DENSE_ARRAY_LEN => {
            data.resize(len, Value::EMPTY)
        }
        ElementsKind::PackedValues(data) => data.truncate(len),
        ElementsKind::Sparse(map) => map.shrink(length),
        ElementsKind::Empty if length > 0 && length <= MAX_DENSE_ARRAY_LEN => {
            *kind = ElementsKind::PackedValues(vec![Value::EMPTY; len]);
        }
        ElementsKind::Empty => {}
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => unreachable!(),
    }
}

fn array_shrink_stop(vm: &Vm, header: ObjHeader, current: u32, new_len: u32) -> Option<u32> {
    let mut stop: Option<u32> = None;
    let mut note = |index: u32| {
        if index >= new_len && (index < current || header.shape == ShapeId::DICT) {
            stop = Some(stop.map_or(index, |s| s.max(index)));
        }
    };
    if header.flags & (FLAG_SEALED | FLAG_FROZEN) != 0
        && let Some(kind) = header
            .elements
            .and_then(|elements| vm.heap.elements.get(elements))
    {
        let last = match kind {
            ElementsKind::PackedI32(data) => data.len().checked_sub(1).map(|i| i as u32),
            ElementsKind::PackedF64(data) => data.len().checked_sub(1).map(|i| i as u32),
            ElementsKind::PackedValues(data) => data
                .iter()
                .rposition(|value| !value.is_empty())
                .map(|i| i as u32),
            ElementsKind::InlineI32 { len, .. } => {
                usize::from(*len).checked_sub(1).map(|i| i as u32)
            }
            ElementsKind::InlineValue(_) => Some(0),
            ElementsKind::Sparse(map) => map
                .iter()
                .filter(|entry| !entry.1.is_empty())
                .map(|(index, _)| *index)
                .max(),
            ElementsKind::Empty => None,
        };
        if let Some(index) = last {
            note(index);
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
