// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache License 2.0.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::ObjHeader;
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
        crate::heap::ElementsKind::Sparse(crate::heap::SparseElements::with_len(length))
    } else {
        crate::heap::ElementsKind::PackedValues(vec![Value::EMPTY; length as usize])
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
    let current_len = array_length(vm, id).max(stored_len.max(0.0).min(f64::from(u32::MAX)) as u32);
    let mut final_len = new_len;
    let mut blocked = false;
    if new_len < current_len
        && let Some(stop) = array_shrink_stop(vm, id, header, current_len, new_len)
    {
        final_len = stop.saturating_add(1);
        blocked = true;
    }
    if vm.heap.header(id).shape == ShapeId::DICT {
        let aux = vm.heap.header(id).aux;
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
        }
        bump_proto_if_needed(vm, id);
    } else if final_len > MAX_DENSE_ARRAY_LEN
        && let Some(elements_id) = vm.heap.header(id).elements
        && let Some(mut kind) = vm.heap.elements.get_mut(elements_id)
        && !matches!(&*kind, crate::heap::ElementsKind::Sparse(_))
    {
        kind.make_sparse(final_len);
    }
    let header = vm.heap.header(id);
    let Some(elements_id) = header.elements else {
        attach_hole_elements(vm, id, final_len);
        return Ok(!blocked);
    };
    let Some(mut kind) = vm.heap.elements.get_mut(elements_id) else {
        return Ok(!blocked);
    };
    match &mut *kind {
        crate::heap::ElementsKind::PackedI32(data) => {
            if final_len as usize <= data.len() {
                data.truncate(final_len as usize);
            } else if final_len <= MAX_DENSE_ARRAY_LEN {
                kind.promote_to_values();
                if let crate::heap::ElementsKind::PackedValues(values) = &mut *kind {
                    values.resize(final_len as usize, Value::EMPTY);
                }
            }
        }
        crate::heap::ElementsKind::PackedF64(data) => {
            if final_len as usize <= data.len() {
                data.truncate(final_len as usize);
            } else if final_len <= MAX_DENSE_ARRAY_LEN {
                kind.promote_to_values();
                if let crate::heap::ElementsKind::PackedValues(values) = &mut *kind {
                    values.resize(final_len as usize, Value::EMPTY);
                }
            }
        }
        crate::heap::ElementsKind::PackedValues(data) if final_len <= MAX_DENSE_ARRAY_LEN => {
            data.resize(final_len as usize, Value::EMPTY)
        }
        crate::heap::ElementsKind::PackedValues(data) => data.truncate(final_len as usize),
        crate::heap::ElementsKind::Sparse(map) => {
            let old_len = map.length();
            if final_len < old_len {
                if old_len - final_len <= 64 {
                    for key in final_len..old_len {
                        map.remove(&key);
                    }
                } else {
                    map.retain(|key, _| *key < final_len);
                }
            }
            map.set_length(final_len);
        }
        crate::heap::ElementsKind::Empty => {
            if final_len > 0 && final_len <= MAX_DENSE_ARRAY_LEN {
                *kind =
                    crate::heap::ElementsKind::PackedValues(vec![Value::EMPTY; final_len as usize]);
            }
        }
    }
    drop(kind);
    if final_len <= current_len
        && let Some(mut dict) = if vm.heap.header(id).shape == ShapeId::DICT {
            vm.heap.dicts.get_raw_mut(vm.heap.header(id).aux)
        } else {
            None
        }
    {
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
