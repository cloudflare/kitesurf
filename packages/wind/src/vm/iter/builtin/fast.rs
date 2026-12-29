// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast paths for untouched built-in iterators: opening, stepping and closing without a
//! result object.

use core::num::NonZeroI32;

use super::*;
use crate::compiler::bytecode::{YIELD_RETURN_PATH, decode_bx};
use crate::heap::data::{GEN_FLAG_INITIAL, GEN_FLAG_YIELDSTAR};
use crate::value::ElementsId;
use crate::vm::iter::seq::{DenseSeq, SeqCursor};

#[inline(never)]
    match header.kind {
        ObjectKind::Generator => Some((source, plain_generator_next_header(vm, header)?)),
        ObjectKind::Map
            if header.shape == ShapeId::EMPTY
                && header.proto == vm.intrinsics.map_proto
                && map_is_intact(vm) =>
        {
            Some((encode_collection_cursor(0), source))
        }
        ObjectKind::Set
            if header.shape == ShapeId::EMPTY
                && header.proto == vm.intrinsics.set_proto
                && set_is_intact(vm) =>
        {
            Some((encode_collection_cursor(0), source))
        }
        _ => None,
    }
}

/// Returns the jump distance past the fallback, or `None` for any other iterable.
#[inline]
pub(in crate::vm) fn open_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let arg0 = decode_bx(word);
    let source = pin.reg(usize::from(arg0 as u8));
    let Some(id) = source.as_object() else {
        return open_string_cursor(vm, pin, source, arg0, payload);
    };
    let header = vm.heap.header(id);
        if header.shape != ShapeId::DENSE_ARRAY
            || header.proto != vm.intrinsics.array_proto
            || !is_intact(vm)
        {
            return None;
        }
        (Value::from_i32(0), source)
    } else {
    };
    let iter_slot = usize::from(arg0 >> 8);
    let step = NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32)?;
    pin.set_reg(iter_slot, iter);
    pin.set_reg(iter_slot + 1, next);
    Some(step)
}

/// Opens a loop over a string that still iterates the built-in way, without an iterator object.
#[inline(never)]
fn open_string_cursor(
    vm: &mut Vm,
    pin: Pin,
    source: Value,
    arg0: u16,
    payload: u32,
) -> Option<NonZeroI32> {
    let id = source.as_string()?;
    if !string_is_intact(vm) {
        return None;
    }
    let iter_slot = usize::from(arg0 >> 8);
    let step = NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32)?;
    pin.set_reg(iter_slot, Value::from_i32(0));
    pin.set_reg(iter_slot + 1, source);
    Some(step)
}

/// Opens an untouched async generator without `exec_ext` or a `[Symbol.asyncIterator]` call.
/// Returns the jump distance past the fallback, or 2 to run the fallback JS bytecode.
#[inline(never)]
pub(in crate::vm) fn open_async_iter_fast(
    vm: &mut Vm,
    base: usize,
    word: u32,
    payload: u32,
) -> NonZeroI32 {
    let fallthrough = NonZeroI32::new(2).unwrap();
    let arg0 = decode_bx(word);
    let Some(source) = vm.regs.get(base + usize::from(arg0 as u8)).copied() else {
        return fallthrough;
    };
    let Some(id) = source.as_object() else {
        return fallthrough;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Generator || header.shape != ShapeId::EMPTY {
        return fallthrough;
    }
    if iteration_flags(vm) & ASYNC_GENERATOR_INTACT == 0 {
        return fallthrough;
    }
    let Some(async_gen_proto) = vm.intrinsics.async_generator.proto else {
        return fallthrough;
    };
    let plain = match header.proto {
        Some(proto) if proto == async_gen_proto => true,
        Some(proto) => {
            let proto_header = vm.heap.header(proto);
            proto_header.kind == ObjectKind::Ordinary
                && proto_header.shape == ShapeId::EMPTY
                && proto_header.proto == Some(async_gen_proto)
        }
        None => false,
    };
    let Some(next) = vm.intrinsics.async_generator.next else {
        return fallthrough;
    };
    let iter_slot = base + usize::from(arg0 >> 8);
    if !plain || iter_slot + 1 >= vm.regs.len() {
        return fallthrough;
    }
    vm.regs[iter_slot] = source;
    vm.regs[iter_slot + 1] = Value::from_object(next);
    NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32).unwrap_or(fallthrough)
}

#[inline(never)]
fn close_plain_generator_fast(vm: &mut Vm, id: ObjectId) -> bool {
    if iteration_flags(vm) & GENERATOR_RETURN_INTACT == 0 {
        return false;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Generator || header.shape != ShapeId::EMPTY {
        return false;
    }
    let Some(gen_proto) = vm.intrinsics.generator.proto else {
        return false;
    };
    let plain = match header.proto {
        Some(proto) if proto == gen_proto => true,
        Some(proto) => {
            let proto_header = vm.heap.header(proto);
            proto_header.kind == ObjectKind::Ordinary
                && proto_header.shape == ShapeId::EMPTY
                && proto_header.proto == Some(gen_proto)
        }
        None => false,
    };
    if !plain {
        return false;
    }
    let payload = header.payload as u32;
    match super::super::resume::try_discard_parked(vm, id) {
        Some(true) => {
            super::super::gen_impl::complete_generator(vm, payload);
            true
        }
        Some(false) => false,
        None => {
            let Some(data) = vm.heap.generators.get_raw(payload) else {
                return false;
            };
            let closable = !data.is_async_queue()
                && match data.state {
                    GeneratorState::Completed | GeneratorState::SuspendedStart => true,
                    GeneratorState::SuspendedYield => {
                        data.flags & (GEN_FLAG_YIELDSTAR | GEN_FLAG_INITIAL) == 0
                            && data.reg & YIELD_RETURN_PATH == 0
                    }
                    GeneratorState::Executing => false,
                };
            if closable {
                super::super::gen_impl::complete_generator(vm, payload);
            }
            closable
        }
    }
}

/// Skips `IteratorClose` for an active array cursor when no `return` method exists.
/// Falls back to `exec_ext` when prototypes changed or the iterator is not an array.
#[inline]
pub(in crate::vm) fn skip_close_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let iter_slot = usize::from(decode_bx(word) >> 8);
    let raw = pin.reg(iter_slot);
    if let Some(id) = raw.as_object() {
        if !close_plain_generator_fast(vm, id) {
            return None;
        }
        return NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32);
    }
    let source = pin.reg(iter_slot + 1);
    let intact = if raw.as_i32().is_some_and(|pos| pos >= 0) {
        if source.as_string().is_some() {
            string_is_intact(vm)
        } else {
            is_intact(vm)
        }
        }
    } else {
        false
    };
    if !intact {
        return None;
    }
    NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32)
}

#[inline(never)]
    vm: &mut Vm,
    payload: u32,
    }
    }
    }
}

/// Steps a loop over a string by one character, kept apart from the path of arrays.
#[inline(never)]
fn step_string_cursor(
    vm: &mut Vm,
    pin: Pin,
    source: Value,
    arg0: u16,
    payload: u32,
    pos: i32,
) -> Option<NonZeroI32> {
    let id = source.as_string()?;
    let iter_reg = usize::from(arg0 >> 8);
    let val_reg = usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    let Some((piece, next)) = vm.heap.strings.next_code_point(id, pos as u32) else {
        pin.set_reg(val_reg, Value::UNDEFINED);
        pin.set_reg(iter_reg + 2, Value::TRUE);
        return NonZeroI32::new(base_delta);
    };
    pin.set_reg(iter_reg, Value::from_i32(next as i32));
    pin.set_reg(val_reg, Value::from_string(piece));
    NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32)
}

    let header = vm.heap.header(id);
    let seq = DenseSeq::of_typed_array(vm, &header)?;
    if let Some(value) = seq.get(pos as usize) {
/// Steps a packed array cursor straight from dispatch without `exec_ext` or `Result`.
/// Holes, sparse arrays, dict-shaped lengths, and other iterators fall back to `exec_ext`.
#[inline(never)]
pub(in crate::vm) fn step_array_iter(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    iter_val: Value,
) -> Option<NonZeroI32> {
    if pos < 0 {
    }
    let arg0 = decode_bx(word);
    let iter_reg = usize::from(arg0 >> 8);
    let source = pin.reg(iter_reg + 1);
    let Some(id) = source.as_object() else {
        return step_string_cursor(vm, pin, source, arg0, payload, pos);
    };
    let index = pos as usize;
        .heap
        .elements_of(id)
    let val_reg = usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    if let Some(value) = item {
        let skip = ((payload >> 24) & 1) as i32;
        let step = NonZeroI32::new(base_delta + skip)?;
        pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
        pin.set_reg(val_reg, value);
        return Some(step);
    }
        return None;
    }
    let step = NonZeroI32::new(base_delta)?;
    pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
    pin.set_reg(val_reg, Value::UNDEFINED);
    pin.set_reg(iter_reg + 2, Value::TRUE);
    Some(step)
}

#[inline]
pub(in crate::vm) fn unpack_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    let arg0 = decode_bx(word);
    let source = pin.reg(usize::from(arg0 as u8));
    let Some(id) = source.as_object() else {
    };
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
    };
        || ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY
        || ObjectId::from_raw((word0 >> 32) as u32) != vm.intrinsics.array_proto
        || !is_intact(vm)
    {
    }
    let count = (payload >> 24) as usize;
    let dst = usize::from(arg0 >> 8);
    let elements = ElementsId::from_raw(word1 as u32);
    // For `ShapeId::DENSE_ARRAY`, `None`/`Empty` elements always imply length 0 because
    // `new Array(n)` and `length = n` allocate `PackedValues` or `Sparse` storage.
    let kind = elements.and_then(|eid| vm.heap.elements.get(eid));
    let seq = DenseSeq::of_elements(kind)?;
    if seq.has_hole(count) {
        return None;
    }
    let mut cursor = SeqCursor::new();
    for i in 0..count {
        let value = cursor.take(seq).unwrap_or(Value::UNDEFINED);
        pin.set_reg(dst + i, value);
    }
}
