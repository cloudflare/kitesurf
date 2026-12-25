// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::array_from_values;
use super::super::builtin;
use super::*;
use super::parked;
use super::parked::loop_consumer;
use super::typed_array;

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
            if let Some(step) = step_array_iterator(vm, id, base, arg0, payload) {
                return step;
            }
            return typed_array::step(vm, base, id, arg0 as u8, payload);
        }
        return if !is_builtin_next(vm, next_id) { 2 } else { -1 };
    }
    match iterator.as_i32().filter(|&p| p < 0) {
        Some(pos) => builtin::step_set_iter(vm, base, iter, arg0, payload, next, (!pos) as u64),
        None => -1,
    }
}

/// Steps an unchanged array iterator over a dense array from the loop, without `exec_ext`.
/// Returns `None` for any other iterator, a hole, or an end that needs the general path.
#[inline(never)]
fn step_array_iterator(
    vm: &mut Vm,
    id: ObjectId,
    base: usize,
    arg0: u16,
    payload: u32,
) -> Option<i32> {
    if Some(vm.heap.header(id).shape) != vm.intrinsics.array_iterator_shape {
        return None;
    }
    // The three fields of an array iterator: target, index and kind.
    let target = vm.heap.inline_value(id, 0).as_object()?;
    let index = vm.heap.inline_value(id, 1).as_i32()?;
    let kind = vm.heap.inline_value(id, 2).as_i32()?;
    let val_slot = base + usize::from(arg0 as u8);
    let step = 2 + crate::vm::sign_extend_24(payload) as i32 + ((payload >> 24) & 1) as i32;
    if index == i32::MAX
        || vm.heap.kind_of(target) != ObjectKind::Array
        || val_slot >= vm.regs.len()
        || step <= 0
    {
        return None;
    }
    let element = vm
        .heap
        .elements_of(target)
        .and_then(|elements| vm.heap.elements.get_elem(elements, index as u32))
        .filter(|value| !value.is_empty())?;
    let item = match kind {
        0 => Value::from_i32(index),
        1 => element,
        _ => array_from_values(vm, &[Value::from_i32(index), element]),
    };
    vm.heap.set_inline_value(id, 1, Value::from_i32(index + 1));
    vm.regs[val_slot] = item;
    Some(step)
}

#[inline(always)]
fn is_builtin_next(vm: &Vm, next: Option<ObjectId>) -> bool {
    let Some(id) = next else {
        return false;
    };
    let intrinsics = &vm.intrinsics;
    Some(id) == intrinsics.array_iterator.next
        || Some(id) == intrinsics.map_iterator.next
        || Some(id) == intrinsics.set_iterator.next
        || Some(id) == intrinsics.generator.next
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
