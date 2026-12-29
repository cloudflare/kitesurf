// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-shot array destructuring over intact built-in iterables and dense arrays.
//! Every path roots the source before allocating so GC may run between elements.

use super::*;
use crate::builtins::with_roots;
use crate::value::StringId;

#[inline(never)]
pub(in crate::vm) fn unpack_array_builtin(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    arg0: u16,
    payload: u32,
) -> Result<bool, JsError> {
    let source = vm
        .regs
        .get(base + usize::from(arg0 as u8))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let dst = base + usize::from(arg0 >> 8);
    let count = (payload >> 24) as usize;
    if dst + count > vm.regs.len() {
        return Ok(false);
    }
    if let Some(id) = source.as_string() {
        return Ok(unpack_string(vm, source, id, dst, count));
    }
    let Some(id) = source.as_object() else {
        return Ok(false);
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Set => Ok(unpack_set(vm, id, header, dst, count)),
        ObjectKind::Map => unpack_map(vm, source, id, header, dst, count),
        ObjectKind::TypedArray => unpack_typed_array(vm, source, header, dst, count),
        ObjectKind::Array => unpack_array(vm, host, source, id, dst, count, payload),
        ObjectKind::Ordinary => unpack_ordinary(vm, source, id, header, dst, count),
        _ => Ok(false),
    }
}

fn fill_undefined(vm: &mut Vm, dst: usize, count: usize) {
    for i in 0..count {
        vm.regs[dst + i] = Value::UNDEFINED;
    }
}

fn fill_unpacked<T>(
    vm: &mut Vm,
    dst: usize,
    count: usize,
    mut next: impl FnMut(&mut Vm, usize) -> Result<Option<T>, JsError>,
    mut map: impl FnMut(&mut Vm, T) -> Value,
) -> Result<bool, JsError> {
    let mut exhausted = false;
    for i in 0..count {
        let value = if exhausted {
            Value::UNDEFINED
        } else {
            match next(vm, i)? {
                Some(item) => map(vm, item),
                None => {
                    exhausted = true;
                    Value::UNDEFINED
                }
            }
        };
        vm.regs[dst + i] = value;
    }
    Ok(exhausted)
}

fn unpack_string(vm: &mut Vm, source: Value, id: StringId, dst: usize, count: usize) -> bool {
    if !string_is_intact(vm) {
        return false;
    }
    vm.heap.strings.flatten(id);
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let mut pos = 0u32;
        for i in 0..count {
            let value = match vm.heap.strings.next_code_point(id, pos) {
                Some((piece, next)) => {
                    pos = next;
                    Value::from_string(piece)
                }
                None => Value::UNDEFINED,
            };
            vm.regs[dst + i] = value;
        }
        Ok(true)
    })
    .unwrap_or(false)
}

fn unpack_set(vm: &mut Vm, id: ObjectId, header: ObjHeader, dst: usize, count: usize) -> bool {
    if header.proto != vm.intrinsics.set_proto
        || (header.shape != ShapeId::EMPTY && own_entry(vm, id, iterator_atom()).is_some())
        || !set_is_intact(vm)
    {
        return false;
    }
    let payload = header.payload as u32;
    let mut cursor = 0u64;
    for i in 0..count {
        let value = collections::keyed::next_entry::<Value>(vm, payload, &mut cursor)
            .unwrap_or(Value::UNDEFINED);
        vm.regs[dst + i] = value;
    }
    true
}

fn unpack_map(
    vm: &mut Vm,
    source: Value,
    id: ObjectId,
    header: ObjHeader,
    dst: usize,
    count: usize,
) -> Result<bool, JsError> {
    if header.proto != vm.intrinsics.map_proto
        || (header.shape != ShapeId::EMPTY && own_entry(vm, id, iterator_atom()).is_some())
        || !map_is_intact(vm)
    {
        return Ok(false);
    }
    let payload = header.payload as u32;
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let mut cursor = 0u64;
        fill_unpacked(
            vm,
            dst,
            count,
            |vm, _| {
                Ok::<_, JsError>(collections::keyed::next_entry::<(Value, Value)>(
                    vm,
                    payload,
                    &mut cursor,
                ))
            },
            |vm, (key, val)| pair_array(vm, key, val),
        )?;
        Ok(true)
    })
}

fn unpack_typed_array(
    vm: &mut Vm,
    source: Value,
    header: ObjHeader,
    dst: usize,
    count: usize,
) -> Result<bool, JsError> {
    let intact = header.shape == ShapeId::EMPTY
        && vm.intrinsics.typed_array_protos.contains(&header.proto)
        && iteration_flags(vm) & TYPED_ARRAY_INTACT != 0;
    if !intact {
        return Ok(false);
    }
    let fast = (header.payload >> 32) as u32;
    if fast != 0
        && (fast & 0xF) as u8 <= crate::realm::TYPED_FLOAT64
        && let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4)
    {
        let kind = (fast & 0xF) as u8;
        for i in 0..count {
            let value = crate::vm::iter::seq::read_dense_typed_elem(bytes, kind, i)
                .unwrap_or(Value::UNDEFINED);
            vm.regs[dst + i] = value;
        }
        return Ok(true);
    }
    with_roots(vm, |vm| {
        vm.root_temp(source);
        fill_unpacked(
            vm,
            dst,
            count,
            |vm, i| typed_array_item(vm, source, i as i32),
            |_vm, value| value,
        )?;
        Ok(true)
    })
}

fn unpack_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    id: ObjectId,
    dst: usize,
    count: usize,
    payload: u32,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    if !is_intact(vm) {
        return Ok(false);
    }
    if header.proto != vm.intrinsics.array_proto {
        let Some(proto) = header.proto else {
            return Ok(false);
        };
        let proto_header = vm.heap.header(proto);
        let plain = proto_header.kind == ObjectKind::Ordinary
            && proto_header.proto == vm.intrinsics.array_proto
            && own_entry(vm, proto, iterator_atom()).is_none()
            && (header.shape == ShapeId::DENSE_ARRAY
                || own_entry(vm, id, iterator_atom()).is_none());
        if !plain {
            return Ok(false);
        }
    } else if header.shape != ShapeId::DENSE_ARRAY && own_entry(vm, id, iterator_atom()).is_some() {
        return Ok(false);
    }
    if header.shape == ShapeId::DENSE_ARRAY && copy_dense_array(vm, id, header, dst, count) {
        return Ok(true);
    }
    let delta = crate::vm::sign_extend_24(payload);
    if vm.native_depth != 0 && delta != 0 {
        return Ok(false);
    }
    with_roots(vm, |vm| {
        vm.root_temp(source);
        fill_unpacked(
            vm,
            dst,
            count,
            |vm, i| array_item(vm, host, source, i as i32),
            |_vm, value| value,
        )?;
        Ok(true)
    })
}

fn copy_dense_array(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    dst: usize,
    count: usize,
) -> bool {
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let len = vm.heap.array_elem_len(&header) as usize;
        for i in 0..count {
            if i >= len {
                vm.regs[dst + i] = Value::UNDEFINED;
                continue;
            }
            let Some(v) = vm.heap.array_elem_get(id, &header, i as u32) else {
                return false;
            };
            vm.regs[dst + i] = v;
        }
        return true;
    }
    let elements = match header.elements {
        Some(eid) => vm.heap.elements.get(eid),
        None => None,
    };
    match elements {
        Some(ElementsKind::InlineI32 { len, data }) => {
            let items = ElementsKind::inline_i32_slice(*len, data);
            for i in 0..count {
                let value = items
                    .get(i)
                    .map_or(Value::UNDEFINED, |&v| Value::from_i32(v));
                vm.regs[dst + i] = value;
            }
        }
        Some(ElementsKind::InlineValue(value)) => {
            if value.is_empty() {
                return false;
            }
            for i in 0..count {
                vm.regs[dst + i] = if i == 0 { *value } else { Value::UNDEFINED };
            }
        }
        Some(ElementsKind::PackedI32(data)) => {
            for i in 0..count {
                let value = data
                    .get(i)
                    .map_or(Value::UNDEFINED, |&v| Value::from_i32(v));
                vm.regs[dst + i] = value;
            }
        }
        Some(ElementsKind::PackedF64(data)) => {
            for i in 0..count {
                let value = data
                    .get(i)
                    .map_or(Value::UNDEFINED, |&v| Value::from_f64(v));
                vm.regs[dst + i] = value;
            }
        }
        Some(ElementsKind::PackedValues(data)) => {
            let end = count.min(data.len());
            if data[..end].iter().any(|v| v.is_empty()) {
                return false;
            }
            for i in 0..count {
                vm.regs[dst + i] = data.get(i).copied().unwrap_or(Value::UNDEFINED);
            }
        }
        Some(ElementsKind::Empty) | None => fill_undefined(vm, dst, count),
        Some(ElementsKind::Sparse(_)) => return false,
    }
    true
}

fn unpack_ordinary(
    vm: &mut Vm,
    source: Value,
    id: ObjectId,
    header: ObjHeader,
    dst: usize,
    count: usize,
) -> Result<bool, JsError> {
    if header.proto == vm.intrinsics.object_proto
        && header.inline_cap >= 3
        && super::fast::is_sloppy_arguments_shape(vm, header.shape)
        && vm.heap.inline_value(id, 2).as_object() == vm.intrinsics.array_values
        && is_intact(vm)
    {
        return Ok(unpack_arguments(vm, id, header, dst, count));
    }
    if header.proto == vm.intrinsics.map_iterator.proto {
        return unpack_collection_iterator(vm, source, id, header, dst, count, true);
    }
    if header.proto == vm.intrinsics.set_iterator.proto {
        return unpack_collection_iterator(vm, source, id, header, dst, count, false);
    }
    if header.proto == vm.intrinsics.array_iterator.proto {
        return unpack_array_iterator(vm, source, id, header, dst, count);
    }
    Ok(false)
}

fn cursor_of(value: Value) -> Option<u64> {
    if let Some(int) = value.as_i32() {
        return u64::try_from(int).ok();
    }
    value.is_f64().then(|| value.as_f64_unchecked() as u64)
}

fn encode_cursor(cursor: u64) -> Value {
    i32::try_from(cursor).map_or_else(|_| Value::from_f64(cursor as f64), Value::from_i32)
}

fn map_item(vm: &mut Vm, kind: u32, key: Value, val: Value) -> Value {
    match kind {
        collections::weak::MAP_KEYS => key,
        collections::weak::MAP_VALUES => val,
        _ => pair_array(vm, key, val),
    }
}

fn set_item(vm: &mut Vm, kind: u32, value: Value) -> Value {
    if kind == collections::weak::SET_VALUES {
        value
    } else {
        pair_array(vm, value, value)
    }
}

fn unpack_collection_iterator(
    vm: &mut Vm,
    source: Value,
    id: ObjectId,
    header: ObjHeader,
    dst: usize,
    count: usize,
    is_map: bool,
) -> Result<bool, JsError> {
    let proto = if is_map {
        vm.intrinsics.map_iterator.proto
    } else {
        vm.intrinsics.set_iterator.proto
    };
    let kind_range = if is_map {
        collections::weak::MAP_KEYS..=collections::weak::MAP_ENTRIES
    } else {
        collections::weak::SET_VALUES..=collections::weak::SET_ENTRIES
    };
    let intact = if is_map {
        map_iter_self_intact(vm)
    } else {
        set_iter_self_intact(vm)
    };
    let plain = header.shape == ShapeId::DICT
        && header.proto == proto
        && kind_range.contains(&header.aux_u32)
        && intact
        && vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|d| d.is_empty());
    if !plain {
        return Ok(false);
    }
    let Some(mut cursor) = cursor_of(vm.heap.inline_value(id, 1)) else {
        fill_undefined(vm, dst, count);
        return Ok(true);
    };
    let Some(target) = vm.heap.inline_value(id, 0).as_object() else {
        return Ok(false);
    };
    let kind = header.aux_u32;
    let payload = vm.heap.header(target).payload as u32;
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let exhausted = if is_map {
            fill_unpacked(
                vm,
                dst,
                count,
                |vm, _| {
                    Ok::<_, JsError>(collections::keyed::next_entry::<(Value, Value)>(
                        vm,
                        payload,
                        &mut cursor,
                    ))
                },
                |vm, (key, val)| map_item(vm, kind, key, val),
            )?
        } else {
            fill_unpacked(
                vm,
                dst,
                count,
                |vm, _| {
                    Ok::<_, JsError>(collections::keyed::next_entry::<Value>(
                        vm,
                        payload,
                        &mut cursor,
                    ))
                },
                |vm, item| set_item(vm, kind, item),
            )?
        };
        let next = if exhausted {
            Value::UNDEFINED
        } else {
            encode_cursor(cursor)
        };
        vm.heap.set_inline_primitive(id, 1, next);
        Ok(true)
    })
}

fn unpack_array_iterator(
    vm: &mut Vm,
    source: Value,
    id: ObjectId,
    header: ObjHeader,
    dst: usize,
    count: usize,
) -> Result<bool, JsError> {
    let plain = Some(header.shape) == vm.intrinsics.array_iterator_shape
        && header.proto == vm.intrinsics.array_iterator.proto
        && array_iter_self_intact(vm);
    if !plain {
        return Ok(false);
    }
    let target = vm.heap.inline_value(id, 0);
    if target.is_undefined() {
        fill_undefined(vm, dst, count);
        return Ok(true);
    }
    let Some(target_id) = target.as_object() else {
        return Ok(false);
    };
    let Some(index) = vm.heap.inline_value(id, 1).as_i32() else {
        return Ok(false);
    };
    let Some(kind) = vm.heap.inline_value(id, 2).as_i32() else {
        return Ok(false);
    };
    if index < 0 || !(0..=2).contains(&kind) || index.checked_add(count as i32).is_none() {
        return Ok(false);
    }
    let target_header = vm.heap.header(target_id);
    let len = match target_header.kind {
        ObjectKind::Array => {
            match dense_array_len(vm, target_id, target_header, index as usize, count) {
                Some(len) => len,
                None => return Ok(false),
            }
        }
        ObjectKind::TypedArray => match dense_typed_len(vm, target_header) {
            Some(len) => len,
            None => return Ok(false),
        },
        _ => return Ok(false),
    };
    with_roots(vm, |vm| {
        vm.root_temp(source);
        fill_unpacked(
            vm,
            dst,
            count,
            |_vm, i| {
                let pos = index as usize + i;
                Ok::<_, JsError>((pos < len).then_some(pos))
            },
            |vm, pos| array_iter_item(vm, target_id, target_header.kind, kind, pos),
        )?;
        let new_index = index + count as i32;
        vm.heap
            .set_inline_primitive(id, 1, Value::from_i32(new_index));
        // Mark exhausted only when at least one step read past `len` and observed `done: true`.
        // Stopping exactly at `len` keeps the iterator live if elements are appended later.
        if new_index as usize > len {
            vm.heap.set_inline_primitive(id, 0, Value::UNDEFINED);
        }
        Ok(true)
    })
}

fn dense_array_len(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    start: usize,
    count: usize,
) -> Option<usize> {
    if header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let len = vm.heap.array_elem_len(&header) as usize;
        let (b, e) = (start.min(len), start.saturating_add(count).min(len));
        let ok = (b..e).all(|i| vm.heap.array_elem_get(id, &header, i as u32).is_some());
        return ok.then_some(len);
    }
    let elements = match header.elements {
        Some(eid) => vm.heap.elements.get(eid),
        None => None,
    };
    let len = match elements {
        Some(ElementsKind::PackedI32(data)) => data.len(),
        Some(ElementsKind::PackedF64(data)) => data.len(),
        Some(ElementsKind::InlineI32 { len, .. }) => usize::from(*len),
        Some(ElementsKind::InlineValue(value)) => {
            if value.is_empty() && start == 0 && count > 0 {
                return None;
            }
            1
        }
        Some(ElementsKind::PackedValues(data)) => {
            let begin = start.min(data.len());
            let end = start.saturating_add(count).min(data.len());
            if data[begin..end].iter().any(|v| v.is_empty()) {
                return None;
            }
            data.len()
        }
        Some(ElementsKind::Sparse(_)) => return None,
        Some(ElementsKind::Empty) | None => 0,
    };
    Some(len)
}

fn dense_typed_len(vm: &Vm, header: ObjHeader) -> Option<usize> {
    let fast = (header.payload >> 32) as u32;
    if fast == 0 || (fast & 0xF) as u8 > crate::realm::TYPED_FLOAT64 {
        return None;
    }
    vm.heap.array_buffers.full_bytes_raw(fast >> 4)?;
    Some(header.aux_u32 as usize)
}

fn array_iter_item(
    vm: &mut Vm,
    target: ObjectId,
    target_kind: ObjectKind,
    kind: i32,
    pos: usize,
) -> Value {
    if kind == 0 {
        return Value::from_i32(pos as i32);
    }
    let elem = if target_kind == ObjectKind::TypedArray {
        read_typed_elem(vm, target, pos)
    } else {
        read_dense_elem(vm, target, pos)
    };
    if kind == 2 {
        pair_array(vm, Value::from_i32(pos as i32), elem)
    } else {
        elem
    }
}

fn read_typed_elem(vm: &Vm, target: ObjectId, pos: usize) -> Value {
    let header = vm.heap.header(target);
    let fast = (header.payload >> 32) as u32;
    let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4) else {
        return Value::UNDEFINED;
    };
    crate::vm::iter::seq::read_dense_typed_elem(bytes, (fast & 0xF) as u8, pos)
        .unwrap_or(Value::UNDEFINED)
}

fn read_dense_elem(vm: &Vm, target: ObjectId, pos: usize) -> Value {
    let h = vm.heap.header(target);
    if h.kind == ObjectKind::Array
        && h.elements.is_none()
        && h.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        return vm
            .heap
            .inline_array_get(target, h.aux_u32, pos as u32)
            .unwrap_or(Value::UNDEFINED);
    }
    let elements = match vm.heap.elements_of(target) {
        Some(eid) => vm.heap.elements.get(eid),
        None => None,
    };
    match elements {
        Some(ElementsKind::PackedI32(data)) => data
            .get(pos)
            .map_or(Value::UNDEFINED, |&v| Value::from_i32(v)),
        Some(ElementsKind::PackedF64(data)) => data
            .get(pos)
            .map_or(Value::UNDEFINED, |&v| Value::from_f64(v)),
        Some(ElementsKind::PackedValues(data)) => data
            .get(pos)
            .copied()
            .filter(|v| !v.is_empty())
            .unwrap_or(Value::UNDEFINED),
        Some(ElementsKind::InlineI32 { len, data }) => ElementsKind::inline_i32_slice(*len, data)
            .get(pos)
            .map_or(Value::UNDEFINED, |&v| Value::from_i32(v)),
        Some(ElementsKind::InlineValue(value)) => {
            if pos == 0 {
                *value
            } else {
                Value::UNDEFINED
            }
        }
        _ => Value::UNDEFINED,
    }
}

fn unpack_arguments(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    dst: usize,
    count: usize,
) -> bool {
    let Some(len) = vm.heap.inline_value(id, 0).as_i32().filter(|&n| n >= 0) else {
        return false;
    };
    let len = len as usize;
    let end = count.min(len);
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let n = vm.heap.array_elem_len(&header) as usize;
        if end > n || (0..end).any(|i| vm.heap.inline_array_get(id, n as u32, i as u32).is_none()) {
            return false;
        }
        for i in 0..count {
            let v = if i < len {
                vm.heap.inline_value(id, i as u8)
            } else {
                Value::UNDEFINED
            };
            vm.regs[dst + i] = v;
        }
        return true;
    }
    let elements = match header.elements {
        Some(eid) => vm.heap.elements.get(eid),
        None => None,
    };
    let present = match elements {
        Some(ElementsKind::PackedValues(data)) => {
            data.len() >= end && data[..end].iter().all(|v| !v.is_empty())
        }
        Some(ElementsKind::PackedI32(data)) => data.len() >= end,
        Some(ElementsKind::PackedF64(data)) => data.len() >= end,
        Some(ElementsKind::InlineI32 { len, .. }) => usize::from(*len) >= end,
        Some(ElementsKind::InlineValue(value)) => end == 0 || (end == 1 && !value.is_empty()),
        Some(ElementsKind::Empty) | None => end == 0,
        Some(ElementsKind::Sparse(_)) => false,
    };
    if !present {
        return false;
    }
    for i in 0..count {
        let value = if i >= len {
            Value::UNDEFINED
        } else {
            read_dense_elem(vm, id, i)
        };
        vm.regs[dst + i] = value;
    }
    true
}
