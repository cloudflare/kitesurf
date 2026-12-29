// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::builtin;
use super::*;
use super::parked;
use super::parked::loop_consumer;
use super::super::seq;
use crate::builtins::collections;
use crate::builtins::collections::weak;

#[inline(never)]
pub(crate) fn step_object_iter(vm: &mut Vm, word: u32, payload: u32, instr_pc: u32) -> i32 {
    let arg0 = decode_bx(word);
    let base = vm.top_reg_base();
    let iter = base + usize::from(arg0 >> 8);
    let Some(&[iterator, next]) = vm.regs.get(iter..iter + 2) else {
        return -1;
    };
    let next_id = next.as_object();
    if let Some(id) = iterator.as_object() {
        if next_id.is_some() && next_id == vm.intrinsics.generator.next {
            if parked::resume_parked(vm, id, arg0 as u8, payload, instr_pc) {
                return 0;
            }
            if let Some(caller) = vm.frames.last_mut() {
                caller.set_pc(instr_pc + 2);
            }
            let consumer = loop_consumer(arg0 as u8, payload);
            if resume_plain(vm, id, Value::UNDEFINED, consumer).is_some() {
                return 0;
            }
            return -1;
        }
        if next_id.is_some() && next_id == vm.intrinsics.array_iterator.next {
            return step_array_iter_obj(vm, id, base, iter, arg0, payload);
        }
        if next_id.is_some() && next_id == vm.intrinsics.map_iterator.next {
            return step_collection_iterator(vm, id, base, iter, arg0, payload, true);
        }
        if next_id.is_some() && next_id == vm.intrinsics.set_iterator.next {
            return step_collection_iterator(vm, id, base, iter, arg0, payload, false);
        }
        if next_id.is_some() && next_id == vm.intrinsics.regexp_iterator.next {
            return step_regexp_iterator(vm, id, base, iter, arg0, payload);
        }
        return 2;
    }
    -1
}

/// Steps an unchanged array iterator over a dense array or typed array from the loop.
/// Returns `-1` for any other iterator, a hole, or an end that needs the general path.
#[inline(never)]
fn step_array_iter_obj(
    vm: &mut Vm,
    id: ObjectId,
    base: usize,
    iter: usize,
    arg0: u16,
    payload: u32,
) -> i32 {
    if Some(vm.heap.header(id).shape) != vm.intrinsics.array_iterator_shape {
        return -1;
    }
    let val_slot = base + usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    if base_delta <= 0 || iter + 2 >= vm.regs.len() || val_slot >= vm.regs.len() {
        return -1;
    }
    let target = vm.heap.inline_value(id, 0);
    if target.is_undefined() {
        vm.regs[val_slot] = Value::UNDEFINED;
        vm.regs[iter + 2] = Value::TRUE;
        return base_delta;
    }
    let Some(target_id) = target.as_object() else {
        return -1;
    };
    match vm.heap.kind_of(target_id) {
        ObjectKind::Array => {
            step_dense_array_iterator(vm, id, target_id, iter, val_slot, base_delta, payload)
        }
        ObjectKind::TypedArray => seq::typed_array_step(vm, base, iter, id, arg0 as u8, payload),
        _ => -1,
    }
}

#[inline(always)]
fn step_dense_array_iterator(
    vm: &mut Vm,
    id: ObjectId,
    target_id: ObjectId,
    iter: usize,
    val_slot: usize,
    base_delta: i32,
    payload: u32,
) -> i32 {
    let Some(index) = vm.heap.inline_value(id, 1).as_i32() else {
        return -1;
    };
    let Some(kind) = vm.heap.inline_value(id, 2).as_i32() else {
        return -1;
    };
    if index < 0 || index == i32::MAX {
        return -1;
    }
    let header = vm.heap.header(target_id);
    if header.shape != ShapeId::DENSE_ARRAY {
        return -1;
    }
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        return -1;
    }
    let elements = match header.elements {
        Some(eid) => vm.heap.elements.get(eid),
        None => None,
    };
    let (element, len) = match elements {
        Some(ElementsKind::PackedI32(data)) => {
            let item = data.get(index as usize).map(|&v| Value::from_i32(v));
            (item, data.len() as u32)
        }
        Some(ElementsKind::PackedF64(data)) => {
            let item = data.get(index as usize).map(|&v| Value::from_f64(v));
            (item, data.len() as u32)
        }
        Some(ElementsKind::PackedValues(data)) => {
            let item = data.get(index as usize).copied().filter(|v| !v.is_empty());
            (item, data.len() as u32)
        }
        Some(ElementsKind::InlineI32 { len, data }) => {
            let item = ElementsKind::inline_i32_slice(*len, data)
                .get(index as usize)
                .map(|&v| Value::from_i32(v));
            (item, u32::from(*len))
        }
        Some(ElementsKind::InlineValue(value)) => {
            let item = (index == 0 && !value.is_empty()).then_some(*value);
            (item, 1)
        }
        Some(ElementsKind::Sparse(_)) => return -1,
        Some(ElementsKind::Empty) | None => (None, 0),
    };
    if index as u32 >= len {
        vm.heap.set_inline_primitive(id, 0, Value::UNDEFINED);
        vm.regs[val_slot] = Value::UNDEFINED;
        vm.regs[iter + 2] = Value::TRUE;
        return base_delta;
    }
    let item = match kind {
        0 => Value::from_i32(index),
        1 => match element {
            Some(value) => value,
            None => return -1,
        },
        2 => match element {
            Some(value) => builtin::pair_array(vm, Value::from_i32(index), value),
            None => return -1,
        },
        _ => return -1,
    };
    let step = base_delta + ((payload >> 24) & 1) as i32;
    if step <= 0 {
        return -1;
    }
    vm.heap
        .set_inline_primitive(id, 1, Value::from_i32(index + 1));
    vm.regs[val_slot] = item;
    step
}

#[inline(never)]
fn step_collection_iterator(
    vm: &mut Vm,
    id: ObjectId,
    base: usize,
    iter: usize,
    arg0: u16,
    payload: u32,
    is_map: bool,
) -> i32 {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary {
        return -1;
    }
    let kind = header.aux_u32;
    let in_range = if is_map {
        (weak::MAP_KEYS..=weak::MAP_ENTRIES).contains(&kind)
    } else {
        (weak::SET_VALUES..=weak::SET_ENTRIES).contains(&kind)
    };
    if !in_range {
        return -1;
    }
    let val_slot = base + usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    if base_delta <= 0 || iter + 2 >= vm.regs.len() || val_slot >= vm.regs.len() {
        return -1;
    }
    let position = vm.heap.inline_value(id, 1);
    let mut cursor = if let Some(i) = position.as_i32() {
        i as u64
    } else if position.is_f64() {
        position.as_f64_unchecked() as u64
    } else {
        vm.regs[val_slot] = Value::UNDEFINED;
        vm.regs[iter + 2] = Value::TRUE;
        return base_delta;
    };
    let Some(target) = vm.heap.inline_value(id, 0).as_object() else {
        return -1;
    };
    let table_payload = vm.heap.header(target).payload as u32;
    let item = if is_map {
        collections::keyed::next_entry::<(Value, Value)>(vm, table_payload, &mut cursor).map(
            |(key, val)| match kind {
                weak::MAP_KEYS => key,
                weak::MAP_VALUES => val,
                _ => builtin::pair_array(vm, key, val),
            },
        )
    } else {
        collections::keyed::next_entry::<Value>(vm, table_payload, &mut cursor).map(|val| {
            if kind == weak::SET_VALUES {
                val
            } else {
                builtin::pair_array(vm, val, val)
            }
        })
    };
    let Some(item) = item else {
        vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
        vm.regs[val_slot] = Value::UNDEFINED;
        vm.regs[iter + 2] = Value::TRUE;
        return base_delta;
    };
    let next_pos =
        i32::try_from(cursor).map_or_else(|_| Value::from_f64(cursor as f64), Value::from_i32);
    vm.heap.set_inline_primitive(id, 1, next_pos);
    vm.regs[val_slot] = item;
    base_delta + ((payload >> 24) & 1) as i32
}

/// Copies registers into `saved` while checking for GC-managed tags so LLVM keeps an inline
/// loop instead of `memory.copy` and numeric yields can skip the write barrier.
#[inline(always)]
pub(super) fn save_values(from: &[Value], to: &mut [Value]) -> bool {
    let mut gc = false;
    for (&src, dst) in from.iter().zip(to) {
        *dst = src;
        gc |= src.is_gc_managed();
    }
    gc
}

/// Copies registers into `saved` with a SIMD OR accumulator so LLVM keeps an inline
/// loop instead of `memory.copy` without scalarized per-element tag branches.
#[inline(always)]
pub(crate) fn copy_values(from: &[Value], to: &mut [Value]) -> bool {
    let mut acc = 0u64;
    for (&src, dst) in from.iter().zip(to) {
        *dst = src;
        acc |= src.to_bits();
    }
    acc != 0
}

/// Steps an intact plain RegExp string iterator directly into the loop register without
/// allocating `{ value, done }`; falls back to `exec_ext` on custom `exec` or fuel errors.
#[inline(never)]
fn step_regexp_iterator(
    vm: &mut Vm,
    id: ObjectId,
    base: usize,
    iter: usize,
    arg0: u16,
    payload: u32,
) -> i32 {
    let val_slot = base + usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    if base_delta <= 0 || iter + 2 >= vm.regs.len() || val_slot >= vm.regs.len() {
        return -1;
    }
    match crate::builtins::regexp::step_match_all_iter(vm, id) {
        Some(Ok(Some(item))) => {
            vm.regs[val_slot] = item;
            base_delta + ((payload >> 24) & 1) as i32
        }
        Some(Ok(None)) => {
            vm.regs[val_slot] = Value::UNDEFINED;
            vm.regs[iter + 2] = Value::TRUE;
            base_delta
        }
        Some(Err(_)) | None => -1,
    }
}
