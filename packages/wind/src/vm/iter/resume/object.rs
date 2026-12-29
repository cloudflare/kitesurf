// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::builtin;
use super::*;
use super::parked;
use super::parked::loop_consumer;
use super::super::seq;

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
        }
    }
}

#[inline(never)]
    vm: &mut Vm,
    id: ObjectId,
    base: usize,
    arg0: u16,
    payload: u32,
    if Some(vm.heap.header(id).shape) != vm.intrinsics.array_iterator_shape {
    }
    let val_slot = base + usize::from(arg0 as u8);
        ObjectKind::TypedArray => seq::typed_array_step(vm, base, iter, id, arg0 as u8, payload),
    }
    let item = match kind {
        0 => Value::from_i32(index),
    };
    vm.regs[val_slot] = item;
}

    };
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
