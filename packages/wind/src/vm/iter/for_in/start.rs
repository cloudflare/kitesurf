// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builders for cached for-in lists over dictionaries and element storage.
//! They snapshot keys at loop start so later mutations fall back to checks.

use alloc::vec::Vec;

use super::*;

enum StartElements {
    Empty,
    Dense(u32),
    Present(Vec<u32>),
    Fallback,
}

fn inspect_elements(vm: &Vm, elems_id: ElementsId) -> StartElements {
    let Some(kind) = vm.heap.elements.get(elems_id) else {
        return StartElements::Fallback;
    };
    match kind {
        ElementsKind::Empty => StartElements::Empty,
        ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. } => StartElements::Dense(kind.len()),
        ElementsKind::InlineValue(v) if !v.is_empty() => StartElements::Dense(1),
        ElementsKind::InlineValue(_) => StartElements::Fallback,
        ElementsKind::PackedValues(data) => {
            if data.iter().all(|v| !v.is_empty()) {
                StartElements::Dense(data.len() as u32)
            } else {
                let indices = data
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(i, _)| i as u32)
                    .collect();
                StartElements::Present(indices)
            }
        }
        ElementsKind::Sparse(map) => {
            let mut indices: Vec<u32> = map
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(&i, _)| i)
                .collect();
            crate::cold_sort::cold_sort_u32(&mut indices, &mut |left, right| left.cmp(&right));
            StartElements::Present(indices)
        }
    }
}

pub(super) fn start_elements_regs(
    vm: &mut Vm,
    source: Value,
    id: ObjectId,
    header: ObjHeader,
) -> Option<(Value, i32, Value)> {
    let elems_id = header.elements?;
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    match inspect_elements(vm, elems_id) {
        StartElements::Empty => Some((Value::NULL, FIRST_ITEM as i32, Value::UNDEFINED)),
        StartElements::Fallback => None,
        StartElements::Dense(len) => {
            if len == 0 {
                return Some((Value::NULL, FIRST_ITEM as i32, Value::UNDEFINED));
            }
            let cached = vm.name_lists.find_obj_for_in(
                crate::vm::name_lists::OBJ_FOR_IN_DENSE_LEN,
                None,
                len,
                0,
                epoch,
            );
            if let Some((list, _)) = cached {
                return Some((source, FIRST_ITEM as i32, Value::from_object(list)));
            }
            #[cfg(test)]
            crate::counters::count(crate::counters::Event::NameList);
            let mut items = Vec::with_capacity(1 + len as usize * 2);
            items.push(ELEM_TAG);
            for index in 0..len {
                let text = vm.heap.strings.primitive_text(Value::from_u32(index))?;
                let key = Value::from_string(text);
                vm.root_temp(key);
                items.push(key);
                items.push(Value::from_i32(index as i32));
            }
            let list = new_array(vm, ElementsKind::PackedValues(items));
            let list_id = list.as_object()?;
            let list_elems = vm.heap.elements_of(list_id)?;
            if len <= 1024 {
                let current_epoch = vm.fresh_global_proto_epoch_u32();
                debug_assert_ne!(current_epoch, u32::MAX);
                vm.name_lists.insert_obj_for_in(
                    crate::vm::name_lists::OBJ_FOR_IN_DENSE_LEN,
                    None,
                    len,
                    0,
                    current_epoch,
                    list_id,
                    list_elems,
                );
            }
            Some((source, FIRST_ITEM as i32, list))
        }
        StartElements::Present(indices) => {
            if indices.last().copied().unwrap_or(0) > i32::MAX as u32 {
                return None;
            }
            #[cfg(test)]
            crate::counters::count(crate::counters::Event::NameList);
            let mut items = Vec::with_capacity(1 + indices.len() * 2);
            items.push(ELEM_TAG);
            for &index in &indices {
                let text = vm.heap.strings.primitive_text(Value::from_u32(index))?;
                let key = Value::from_string(text);
                vm.root_temp(key);
                items.push(key);
                items.push(Value::from_i32(index as i32));
            }
            let list = new_array(vm, ElementsKind::PackedValues(items));
            let list_id = list.as_object()?;
            let list_elems = vm.heap.elements_of(list_id)?;
            let current_epoch = vm.fresh_global_proto_epoch_u32();
            debug_assert_ne!(current_epoch, u32::MAX);
            let layout_epoch = vm.heap.elements.layout_epoch();
            vm.name_lists.insert_obj_for_in(
                crate::vm::name_lists::OBJ_FOR_IN_ELEM,
                Some(id),
                elems_id.raw(),
                layout_epoch,
                current_epoch,
                list_id,
                list_elems,
            );
            if indices.is_empty() {
                Some((Value::NULL, FIRST_ITEM as i32, Value::UNDEFINED))
            } else {
                Some((source, FIRST_ITEM as i32, list))
            }
        }
    }
}

pub(super) fn start_dict_regs(
    vm: &mut Vm,
    source: Value,
    id: ObjectId,
    header: ObjHeader,
) -> Option<(Value, i32, Value)> {
    let (empty, dict_epoch) = {
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        (dict.is_empty(), dict.layout_epoch())
    };
    if empty {
        return Some((Value::NULL, FIRST_DICT_ITEM as i32, Value::UNDEFINED));
    }
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::NameList);
    let (names, _) = collect_names(vm, id)?;
    let mut items = Vec::with_capacity(2 + names.len() * 2);
    items.push(DICT_TAG);
    items.push(Value::from_i32(dict_epoch as i32));
    for name in names {
        let key = property::atom_key_value(vm, name);
        vm.root_temp(key);
        items.push(key);
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let pos = dict.position(name)?;
        let entry = dict.slots().get(pos)?;
        let offset = if entry.flags.is_accessor() {
            NO_OFFSET
        } else {
            Value::from_i32(pos as i32)
        };
        items.push(offset);
    }
    let list = new_array(vm, ElementsKind::PackedValues(items));
    let list_id = list.as_object()?;
    let list_elems = vm.heap.elements_of(list_id)?;
    let current_epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(current_epoch, u32::MAX);
    vm.name_lists.insert_obj_for_in(
        crate::vm::name_lists::OBJ_FOR_IN_DICT,
        Some(id),
        header.aux,
        dict_epoch,
        current_epoch,
        list_id,
        list_elems,
    );
    Some((source, FIRST_DICT_ITEM as i32, list))
}

#[inline(never)]
pub(super) fn for_in_start_other_fast(
    vm: &mut Vm,
    pin: Pin,
    d: usize,
    source: Value,
    done_step: i32,
) -> i32 {
    let Some(id) = source.as_object() else {
        return 0;
    };
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return 0;
    };
    let kind = ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8);
    let shape = ShapeId(word0 as u32);
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    let elements = ElementsId::from_raw(word1 as u32);
    if elements.is_none() && kind == ObjectKind::Ordinary && shape == ShapeId::DICT {
        if !proto.is_none_or(|p| crate::vm::name_lists::is_known_empty_for_in_proto(vm, p)) {
            return 0;
        }
        let aux = (word1 >> 32) as u32;
        let Some(dict) = vm.heap.dicts.get_raw(aux) else {
            return 0;
        };
        if dict.is_empty() {
            return finish_fast_empty(pin, d, done_step);
        }
        let dict_epoch = dict.layout_epoch();
        let epoch = vm.heap.shapes.global_proto_epoch_u32();
        let Some((list, list_elems)) = vm.name_lists.find_obj_for_in(
            crate::vm::name_lists::OBJ_FOR_IN_DICT,
            Some(id),
            aux,
            dict_epoch,
            epoch,
        ) else {
            return 0;
        };
        return write_fast_cached(
            vm,
            pin,
            d,
            source,
            FIRST_DICT_ITEM,
            list,
            list_elems,
            done_step,
        );
    }
    let Some(elems_id) = elements else {
        return 0;
    };
    let elem_fast = (kind == ObjectKind::Ordinary && shape == ShapeId::EMPTY)
        || (kind == ObjectKind::Array && shape == ShapeId::DENSE_ARRAY);
    if !elem_fast
        || !proto.is_none_or(|p| crate::vm::name_lists::is_known_empty_for_in_proto(vm, p))
    {
        return 0;
    }
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let Some(kind_ref) = vm.heap.elements.get(elems_id) else {
        return 0;
    };
    match kind_ref {
        ElementsKind::Empty => finish_fast_empty(pin, d, done_step),
        ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. } => {
            let len = kind_ref.len();
            if len == 0 {
                return finish_fast_empty(pin, d, done_step);
            }
            if let Some((list, list_elems)) = vm.name_lists.find_obj_for_in(
                crate::vm::name_lists::OBJ_FOR_IN_DENSE_LEN,
                None,
                len,
                0,
                epoch,
            ) {
                write_fast_list(pin, d, source, FIRST_ITEM, list, list_elems);
                return 2;
            }
            0
        }
        ElementsKind::InlineValue(v) if !v.is_empty() => {
            if let Some((list, list_elems)) = vm.name_lists.find_obj_for_in(
                crate::vm::name_lists::OBJ_FOR_IN_DENSE_LEN,
                None,
                1,
                0,
                epoch,
            ) {
                write_fast_list(pin, d, source, FIRST_ITEM, list, list_elems);
                return 2;
            }
            0
        }
        ElementsKind::PackedValues(_) | ElementsKind::Sparse(_) => {
            let elems_epoch = vm.heap.elements.layout_epoch();
            if let Some((list, list_elems)) = vm.name_lists.find_obj_for_in(
                crate::vm::name_lists::OBJ_FOR_IN_ELEM,
                Some(id),
                elems_id.raw(),
                elems_epoch,
                epoch,
            ) {
                return write_fast_cached(
                    vm, pin, d, source, FIRST_ITEM, list, list_elems, done_step,
                );
            }
            0
        }
        _ => 0,
    }
}
