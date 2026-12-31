// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast paths for untouched built-in iterators: opening, stepping and closing without a
//! result object.

use core::num::NonZeroI32;

use super::*;
use crate::compiler::bytecode::{YIELD_RETURN_PATH, decode_bx};
use crate::heap::data::{GEN_FLAG_INITIAL, GEN_FLAG_YIELDSTAR};
use crate::heap::FLAG_INLINE_ELEMENTS;
use crate::value::ElementsId;
use crate::vm::iter::seq::{DenseSeq, SeqCursor};

#[inline]
pub(super) fn is_sloppy_arguments_shape(vm: &Vm, shape_id: ShapeId) -> bool {
    let Some(s2) = vm.heap.shapes.shape(shape_id) else {
        return false;
    };
    if s2.prop_count() != 3
        || s2.last_atom() != iterator_atom()
        || s2.last_slot().offset != 2
        || s2.last_slot().flags.is_accessor()
    {
        return false;
    }
    let Some(s1) = s2.parent().and_then(|id| vm.heap.shapes.shape(id)) else {
        return false;
    };
    if s1.last_atom() != Atom::CALLEE {
        return false;
    }
    let Some(s0) = s1.parent().and_then(|id| vm.heap.shapes.shape(id)) else {
        return false;
    };
    s0.last_atom() == Atom::LENGTH
        && s0.last_slot().offset == 0
        && !s0.last_slot().flags.is_accessor()
}

#[inline(never)]
fn open_method_fast(
    vm: &mut Vm,
    source: Value,
    header: &ObjHeader,
    mode: u8,
) -> Option<(Value, Value)> {
    let kind = header.kind;
    if kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == vm.intrinsics.array_proto
        && iteration_flags(vm) & ARRAY_METHODS_INTACT != 0
    {
        return match mode {
            1 => Some((encode_tagged_cursor(1, 0), source)),
            2 => Some((Value::from_i32(0), source)),
            3 => Some((encode_tagged_cursor(3, 0), source)),
            _ => None,
        };
    }
    if kind == ObjectKind::Map
        && header.shape == ShapeId::EMPTY
        && header.proto == vm.intrinsics.map_proto
        && iteration_flags(vm) & MAP_METHODS_INTACT != 0
    {
        return match mode {
            1 => Some((encode_tagged_cursor(1, 0), source)),
            2 => Some((encode_tagged_cursor(2, 0), source)),
            3 => Some((encode_collection_cursor(0), source)),
            _ => None,
        };
    }
    if kind == ObjectKind::Set
        && header.shape == ShapeId::EMPTY
        && header.proto == vm.intrinsics.set_proto
        && iteration_flags(vm) & SET_METHODS_INTACT != 0
    {
        return match mode {
            1 | 2 => Some((encode_collection_cursor(0), source)),
            3 => Some((encode_tagged_cursor(3, 0), source)),
            _ => None,
        };
    }
    None
}

#[inline(never)]
fn open_other_fast(
    vm: &mut Vm,
    id: ObjectId,
    source: Value,
    header: &ObjHeader,
) -> Option<(Value, Value)> {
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
        ObjectKind::TypedArray => {
            let plain = header.shape == ShapeId::EMPTY
                && vm.intrinsics.typed_array_protos.contains(&header.proto)
                && iteration_flags(vm) & TYPED_ARRAY_INTACT != 0;
            let fast = (header.payload >> 32) as u32;
            let readable = plain
                && fast != 0
                && (fast & 0xF) as u8 <= crate::realm::TYPED_FLOAT64
                && vm.heap.array_buffers.full_bytes_raw(fast >> 4).is_some();
            readable.then_some((Value::from_i32(0), source))
        }
        ObjectKind::Ordinary => open_ordinary_fast(vm, id, source, header),
        _ => None,
    }
}

#[inline(never)]
fn open_ordinary_fast(
    vm: &mut Vm,
    id: ObjectId,
    source: Value,
    header: &ObjHeader,
) -> Option<(Value, Value)> {
    if Some(header.shape) == vm.intrinsics.array_iterator_shape
        && header.proto == vm.intrinsics.array_iterator.proto
        && iteration_flags(vm) & ARRAY_ITER_SELF_INTACT != 0
    {
        return Some((
            source,
            Value::from_object(vm.intrinsics.array_iterator.next?),
        ));
    }
    if header.shape == ShapeId::DICT
        && header.proto == vm.intrinsics.map_iterator.proto
        && (collections::weak::MAP_KEYS..=collections::weak::MAP_ENTRIES).contains(&header.aux_u32)
        && iteration_flags(vm) & MAP_ITER_SELF_INTACT != 0
        && vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|d| d.is_empty())
    {
        return Some((source, Value::from_object(vm.intrinsics.map_iterator.next?)));
    }
    if header.shape == ShapeId::DICT
        && header.proto == vm.intrinsics.set_iterator.proto
        && (collections::weak::SET_VALUES..=collections::weak::SET_ENTRIES)
            .contains(&header.aux_u32)
        && iteration_flags(vm) & SET_ITER_SELF_INTACT != 0
        && vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|d| d.is_empty())
    {
        return Some((source, Value::from_object(vm.intrinsics.set_iterator.next?)));
    }
    if header.shape == ShapeId::DICT
        && header.proto == vm.intrinsics.regexp_iterator.proto
        && header.aux_u32 == crate::builtins::regexp::REGEXP_STRING_ITER
        && iteration_flags(vm) & REGEXP_ITER_SELF_INTACT != 0
        && vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|d| d.is_empty())
    {
        return Some((
            source,
            Value::from_object(vm.intrinsics.regexp_iterator.next?),
        ));
    }
    if header.proto == vm.intrinsics.object_proto
        && header.inline_cap >= 3
        && is_sloppy_arguments_shape(vm, header.shape)
        && vm.heap.inline_value(id, 2).as_object() == vm.intrinsics.array_values
        && is_intact(vm)
    {
        return Some((encode_collection_cursor(0), source));
    }
    None
}

/// Opens an untouched array, string, built-in iterator, typed array, or arguments cursor.
/// Returns the jump distance past the fallback, or `None` for any other iterable.
#[inline]
pub(in crate::vm) fn open_array_fast(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
) -> Option<NonZeroI32> {
    let arg0 = decode_bx(word);
    let mode = (payload >> 24) as u8;
    let source = pin.reg(usize::from(arg0 as u8));
    let Some(id) = source.as_object() else {
        if mode == KEPT_ARGS_TAG {
            return open_kept_arguments_fast(vm, pin, source, arg0, payload);
        }
        if mode != 0 {
            return None;
        }
        return open_string_cursor(vm, pin, source, arg0, payload);
    };
    let header = vm.heap.header(id);
    let (iter, next) = if mode != 0 && mode != KEPT_ARGS_TAG {
        open_method_fast(vm, source, &header, mode)?
    } else if header.kind == ObjectKind::Array {
        if header.shape != ShapeId::DENSE_ARRAY
            || header.proto != vm.intrinsics.array_proto
            || !is_intact(vm)
        {
            return None;
        }
        (Value::from_i32(0), source)
    } else {
        open_other_fast(vm, id, source, &header)?
    };
    let iter_slot = usize::from(arg0 >> 8);
    let step = NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32)?;
    pin.set_reg(iter_slot, iter);
    pin.set_reg(iter_slot + 1, next);
    Some(step)
}

#[inline(never)]
fn open_kept_arguments_fast(
    vm: &mut Vm,
    pin: Pin,
    source: Value,
    arg0: u16,
    payload: u32,
) -> Option<NonZeroI32> {
    if !source.is_undefined() || !is_intact(vm) {
        return None;
    }
    let argc = vm.frames.last()?.argc();
    let step = NonZeroI32::new(2 + crate::vm::sign_extend_24(payload) as i32)?;
    let iter_slot = usize::from(arg0 >> 8);
    pin.set_reg(iter_slot, encode_tagged_cursor(KEPT_ARGS_TAG, 0));
    pin.set_reg(iter_slot + 1, Value::from_i32(i32::from(argc)));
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
    if vm.heap.strings.text(id).is_none() {
        vm.heap.strings.flatten(id);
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
    } else if let Some((tag, _)) = decode_tagged_cursor(raw) {
        if tag == KEPT_ARGS_TAG {
            is_intact(vm)
        } else {
            match source.as_object().map(|id| vm.heap.kind_of(id)) {
                Some(ObjectKind::Map) => map_is_intact(vm),
                Some(ObjectKind::Set) => set_is_intact(vm),
                Some(ObjectKind::Array) => is_intact(vm),
                Some(ObjectKind::Ordinary) => is_intact(vm),
                _ => false,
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

pub(super) fn step_map_cursor(
    vm: &mut Vm,
    iter_slot: usize,
    payload: u32,
    tag: u8,
    cursor: &mut u64,
) -> Option<Value> {
    let entry = collections::keyed::next_entry::<(Value, Value)>(vm, payload, cursor);
    write(vm, iter_slot, encode_tagged_cursor(tag, *cursor));
    entry.map(|(k, v)| match tag {
        1 => k,
        2 => v,
        _ => pair_array(vm, k, v),
    })
}

/// Steps a register-backed `Map`, `Set`, array method, or `arguments` cursor from
/// `step_array_iter`. Returns `None` for receivers that `exec_ext` has to handle.
#[inline(never)]
fn step_cursor_iter(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    raw: u32,
) -> Option<NonZeroI32> {
    let arg0 = decode_bx(word);
    let iter_reg = usize::from(arg0 >> 8);
    let val_reg = usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    let tag = (raw >> 28) as u8;
    let cursor_u32 = raw & CURSOR_MASK;
    if tag == KEPT_ARGS_TAG {
        // The frame's count is fixed at the call and always fits the registers of this frame.
        // The slot next to the cursor holds the same number, but nothing keeps it unchanged.
        let argc = vm.frames.last().map_or(0, |frame| u32::from(frame.argc()));
        if cursor_u32 >= argc {
            pin.set_reg(val_reg, Value::UNDEFINED);
            pin.set_reg(iter_reg + 2, Value::TRUE);
            return NonZeroI32::new(base_delta);
        }
        let next = !((u32::from(KEPT_ARGS_TAG) << 28) | (cursor_u32 + 1)) as i32;
        pin.set_reg(iter_reg, Value::from_i32(next));
        pin.set_reg(val_reg, pin.reg(1 + cursor_u32 as usize));
        return NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32);
    }
    let source = pin.reg(iter_reg + 1);
    let id = source.as_object()?;
    let (kind, obj_payload) = vm.heap.kind_payload_of(id);
    match kind {
        ObjectKind::Set => {
            let mut cursor = u64::from(cursor_u32);
            let item = collections::keyed::next_entry::<Value>(vm, obj_payload, &mut cursor);
            if cursor > u64::from(CURSOR_MASK) {
                return None;
            }
            let next = Value::from_i32(!(((u32::from(tag) << 28) | (cursor as u32)) as i32));
            if let Some(v) = item {
                let value = if tag == 3 { pair_array(vm, v, v) } else { v };
                pin.set_reg(iter_reg, next);
                pin.set_reg(val_reg, value);
                NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32)
            } else {
                pin.set_reg(iter_reg, next);
                pin.set_reg(val_reg, Value::UNDEFINED);
                pin.set_reg(iter_reg + 2, Value::TRUE);
                NonZeroI32::new(base_delta)
            }
        }
        ObjectKind::Map => {
            let mut cursor = u64::from(cursor_u32);
            let entry =
                collections::keyed::next_entry::<(Value, Value)>(vm, obj_payload, &mut cursor);
            if cursor > u64::from(CURSOR_MASK) {
                return None;
            }
            let next = Value::from_i32(!(((u32::from(tag) << 28) | (cursor as u32)) as i32));
            if let Some((k, v)) = entry {
                let value = match tag {
                    1 => k,
                    2 => v,
                    _ => pair_array(vm, k, v),
                };
                pin.set_reg(iter_reg, next);
                pin.set_reg(val_reg, value);
                NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32)
            } else {
                pin.set_reg(iter_reg, next);
                pin.set_reg(val_reg, Value::UNDEFINED);
                pin.set_reg(iter_reg + 2, Value::TRUE);
                NonZeroI32::new(base_delta)
            }
        }
        ObjectKind::Array => {
            let (word0, word1, word3) = vm.heap.array_header_words(id)?;
            if ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY || cursor_u32 >= CURSOR_MASK {
                return None;
            }
            let (len, elements) = if let Some(eid) = ElementsId::from_raw(word1 as u32) {
                let elements = vm.heap.elements.get(eid);
                if matches!(elements, Some(ElementsKind::Sparse(_))) {
                    return None;
                }
                let len = match elements {
                    Some(k) => k.len(),
                    None => 0,
                };
                (len, elements)
            } else if word3 & u64::from(FLAG_INLINE_ELEMENTS) != 0 {
                ((word3 >> 32) as u32, None)
            } else {
                (0, None)
            };
            if cursor_u32 >= len {
                pin.set_reg(val_reg, Value::UNDEFINED);
                pin.set_reg(iter_reg + 2, Value::TRUE);
                return NonZeroI32::new(base_delta);
            }
            let value = if tag == 1 {
                Value::from_i32(cursor_u32 as i32)
            } else if tag == 3 {
                let elem = match elements {
                    Some(k) => {
                        let elem = k.get(cursor_u32)?;
                        if elem.is_empty() {
                            return None;
                        }
                        elem
                    }
                    None => vm.heap.inline_array_get(id, len, cursor_u32)?,
                };
                pair_array(vm, Value::from_i32(cursor_u32 as i32), elem)
            } else {
                return None;
            };
            let next = !((u32::from(tag) << 28) | (cursor_u32 + 1)) as i32;
            pin.set_reg(iter_reg, Value::from_i32(next));
            pin.set_reg(val_reg, value);
            NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32)
        }
        ObjectKind::Ordinary if tag == 0 => step_arguments_cursor(
            vm, pin, id, iter_reg, val_reg, base_delta, payload, cursor_u32,
        ),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn step_arguments_cursor(
    vm: &mut Vm,
    pin: Pin,
    id: ObjectId,
    iter_reg: usize,
    val_reg: usize,
    base_delta: i32,
    payload: u32,
    cursor: u32,
) -> Option<NonZeroI32> {
    if cursor >= CURSOR_MASK {
        return None;
    }
    let header = vm.heap.header(id);
    if header.inline_cap < 3 || !is_sloppy_arguments_shape(vm, header.shape) {
        return None;
    }
    let len = vm.heap.inline_value(id, 0).as_i32().filter(|&n| n >= 0)?;
    if cursor >= len as u32 {
        pin.set_reg(val_reg, Value::UNDEFINED);
        pin.set_reg(iter_reg + 2, Value::TRUE);
        return NonZeroI32::new(base_delta);
    }
    let idx = cursor as usize;
    let elements = match header.elements {
        Some(eid) => vm.heap.elements.get(eid),
        None => None,
    };
    let value = match elements {
        Some(ElementsKind::PackedValues(data)) => data.get(idx).copied().filter(|v| !v.is_empty()),
        Some(ElementsKind::PackedI32(data)) => data.get(idx).map(|&v| Value::from_i32(v)),
        Some(ElementsKind::PackedF64(data)) => data.get(idx).map(|&v| Value::from_f64(v)),
        Some(ElementsKind::InlineI32 { len, data }) => ElementsKind::inline_i32_slice(*len, data)
            .get(idx)
            .map(|&v| Value::from_i32(v)),
        Some(ElementsKind::InlineValue(v)) => (idx == 0).then_some(*v),
        _ => None,
    };
    let value = value?;
    pin.set_reg(iter_reg, encode_collection_cursor(u64::from(cursor) + 1));
    pin.set_reg(val_reg, value);
    NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32)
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
    if let Some(crate::string::Text::Latin1(bytes)) = vm.heap.strings.text(id) {
        match bytes.get(pos as usize) {
            Some(&b) if b < 128 => {
                pin.set_reg(iter_reg, Value::from_i32(pos + 1));
                pin.set_reg(val_reg, Value::from_string(StringId(u32::from(b) + 1)));
                return NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32);
            }
            None => {
                pin.set_reg(val_reg, Value::UNDEFINED);
                pin.set_reg(iter_reg + 2, Value::TRUE);
                return NonZeroI32::new(base_delta);
            }
            _ => {}
        }
    }
    let Some((piece, next)) = vm.heap.strings.next_code_point(id, pos as u32) else {
        pin.set_reg(val_reg, Value::UNDEFINED);
        pin.set_reg(iter_reg + 2, Value::TRUE);
        return NonZeroI32::new(base_delta);
    };
    pin.set_reg(iter_reg, Value::from_i32(next as i32));
    pin.set_reg(val_reg, Value::from_string(piece));
    NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32)
}

/// Steps a dense local fixed-length `TypedArray` cursor straight from `step_array_iter`.
/// Returns `None` when the view is detached or not a fast whole-buffer value view.
#[inline(never)]
fn step_typed_array_cursor(
    vm: &mut Vm,
    pin: Pin,
    id: ObjectId,
    arg0: u16,
    payload: u32,
    pos: i32,
) -> Option<NonZeroI32> {
    let header = vm.heap.header(id);
    let seq = DenseSeq::of_typed_array(vm, &header)?;
    let iter_reg = usize::from(arg0 >> 8);
    let val_reg = usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    if let Some(value) = seq.get(pos as usize) {
        pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
        pin.set_reg(val_reg, value);
        return NonZeroI32::new(base_delta + ((payload >> 24) & 1) as i32);
    }
    pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
    pin.set_reg(val_reg, Value::UNDEFINED);
    pin.set_reg(iter_reg + 2, Value::TRUE);
    NonZeroI32::new(base_delta)
}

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
    let pos = iter_val.as_i32_unchecked();
    if pos < 0 {
        return step_cursor_iter(vm, pin, word, payload, (!pos) as u32);
    }
    let arg0 = decode_bx(word);
    let iter_reg = usize::from(arg0 >> 8);
    let source = pin.reg(iter_reg + 1);
    let Some(id) = source.as_object() else {
        return step_string_cursor(vm, pin, source, arg0, payload, pos);
    };
    let index = pos as usize;
    let item = match vm
        .heap
        .elements_of(id)
        .and_then(|eid| vm.heap.elements.get(eid))
    {
        Some(ElementsKind::PackedValues(data)) => match data.get(index) {
            Some(&v) if !v.is_empty() => Some(v),
            Some(_) => return None,
            None => None,
        },
        Some(ElementsKind::PackedI32(data)) => data.get(index).map(|&v| Value::from_i32(v)),
        Some(ElementsKind::PackedF64(data)) => data.get(index).map(|&v| Value::from_f64(v)),
        Some(ElementsKind::InlineI32 { len, data }) => ElementsKind::inline_i32_slice(*len, data)
            .get(index)
            .map(|&v| Value::from_i32(v)),
        Some(ElementsKind::InlineValue(value)) => (index == 0).then_some(*value),
        Some(ElementsKind::Empty) => None,
        Some(ElementsKind::Sparse(_)) => return None,
        None => {
            let w3 = vm.heap.get_word(id.raw(), 3);
            if ((w3 >> 16) & 0xFF) != ObjectKind::Array as u64
                || w3 & u64::from(crate::heap::FLAG_INLINE_ELEMENTS) == 0
            {
                None
            } else {
                let len = (w3 >> 32) as u32;
                if index as u32 >= len {
                    None
                } else {
                    Some(vm.heap.inline_array_get(id, len, index as u32)?)
                }
            }
        }
    };
    let val_reg = usize::from(arg0 as u8);
    let base_delta = 2 + crate::vm::sign_extend_24(payload) as i32;
    if let Some(value) = item {
        let skip = ((payload >> 24) & 1) as i32;
        let step = NonZeroI32::new(base_delta + skip)?;
        pin.set_reg(iter_reg, Value::from_i32(pos.saturating_add(1)));
        pin.set_reg(val_reg, value);
        return Some(step);
    }
    let kind = vm.heap.kind_of(id);
    if kind == ObjectKind::TypedArray {
        return step_typed_array_cursor(vm, pin, id, arg0, payload, pos);
    }
    if kind != ObjectKind::Array || vm.heap.shape_of(id) == ShapeId::DICT {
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
) -> Option<NonZeroI32> {
    let delta = crate::vm::sign_extend_24(payload) as i32;
    let fallthrough = NonZeroI32::new(2);
    let arg0 = decode_bx(word);
    let source = pin.reg(usize::from(arg0 as u8));
    let Some(id) = source.as_object() else {
        if source.as_string().is_some() || delta == 0 {
            return None;
        }
        return fallthrough;
    };
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return if delta != 0 { fallthrough } else { None };
    };
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if kind != ObjectKind::Array as u8
        || ShapeId(word0 as u32) != ShapeId::DENSE_ARRAY
        || ObjectId::from_raw((word0 >> 32) as u32) != vm.intrinsics.array_proto
        || !is_intact(vm)
    {
        if delta != 0 {
            if kind == ObjectKind::Generator as u8 {
                return fallthrough;
            }
            if kind == ObjectKind::Ordinary as u8 {
                let proto = ObjectId::from_raw((word0 >> 32) as u32);
                let builtin_iter = proto == vm.intrinsics.array_iterator.proto
                    || proto == vm.intrinsics.map_iterator.proto
                    || proto == vm.intrinsics.set_iterator.proto;
                if !builtin_iter && !is_sloppy_arguments_shape(vm, ShapeId(word0 as u32)) {
                    return fallthrough;
                }
            }
        }
        return None;
    }
    let count = (payload >> 24) as usize;
    let dst = usize::from(arg0 >> 8);
    let elements = ElementsId::from_raw(word1 as u32);
    if elements.is_none()
        && ((word3 >> 16) & 0xFF) == ObjectKind::Array as u64
        && word3 & u64::from(crate::heap::FLAG_INLINE_ELEMENTS) != 0
    {
        let len = (word3 >> 32) as u32;
        let present = count.min(len as usize);
        for i in 0..present {
            let v = vm.heap.inline_array_get(id, len, i as u32)?;
            pin.set_reg(dst + i, v);
        }
        for i in present..count {
            pin.set_reg(dst + i, Value::UNDEFINED);
        }
        return Some(NonZeroI32::new(2 + delta).unwrap_or_else(|| NonZeroI32::new(2).unwrap()));
    }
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
    Some(NonZeroI32::new(2 + delta).unwrap_or_else(|| NonZeroI32::new(2).unwrap()))
}
