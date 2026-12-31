// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct shortcuts for TypedArray `subarray`, `set`, and `fill` on plain local views.
//! Subclasses, altered species, external, resizable, detached, or exotic operands fall back.

use crate::builtins::typed_array::view::{
    AB_GROWABLE, AB_RESIZABLE, AB_SHARED, VIEW_OOB, VIEW_TRACKING, buffer_is_immutable,
    external_buffer_handle,
};
use crate::builtins::typed_array_ops::{TypedArrayKind as Kind, number_bits};
use crate::heap::{ObjectKind, TypedArrayData};
use crate::realm::TYPED_FLOAT64;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;
use crate::vm::call::super_call::alloc_class0_payload;
use crate::vm::iter::typed_array_species_intact;

#[inline(always)]
fn norm_rel_i32(val: Value, len: u32, default: u32) -> Option<u32> {
    if val.is_undefined() {
        return Some(default);
    }
    let int = val.as_i32()?;
    if int >= 0 {
        return Some((int as u32).min(len));
    }
    let shifted = i64::from(len) + i64::from(int);
    Some(if shifted <= 0 { 0 } else { shifted as u32 })
}

/// Creates a plain subarray view directly when receiver species and buffer flags are default.
/// Returns `Value::EMPTY` for non-integer indices, altered species, subclasses, or GC due.
#[inline(never)]
pub(super) fn subarray(vm: &mut Vm, argc: u8, this: Value, first: Value, second: Value) -> Value {
    if vm.heap.call_limit() == 0 {
        return Value::EMPTY;
    }
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let raw = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(raw..raw + 2) else {
        return Value::EMPTY;
    };
    let word3 = g1[1];
    if ((word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64
        || g0[0] as u32 != ShapeId::EMPTY.0
        || (word3 as u16) & (VIEW_TRACKING | VIEW_OOB) != 0
    {
        return Value::EMPTY;
    }
    let payload = g1[0];
    let Some(&view) = vm.heap.typed_arrays.get_raw(payload as u32) else {
        return Value::EMPTY;
    };
    let Some(kind) = Kind::from_code(view.kind) else {
        return Value::EMPTY;
    };
    let Some(buf) = view.buffer else {
        return Value::EMPTY;
    };
    let Some(expected_proto) = vm.intrinsics.typed_array_protos[usize::from(view.kind)] else {
        return Value::EMPTY;
    };
    if (g0[0] >> 32) as u32 != expected_proto.raw() || !typed_array_species_intact(vm) {
        return Value::EMPTY;
    }
    let Some(&[_, buf_word3]) = vm.heap.cells.get(buf.raw() as usize + 1) else {
        return Value::EMPTY;
    };
    if (buf_word3 as u16) & (AB_RESIZABLE | AB_SHARED | AB_GROWABLE) != 0 {
        return Value::EMPTY;
    }
    if vm.heap.external.has_host_objects() && external_buffer_handle(vm, buf).is_some() {
        return Value::EMPTY;
    }
    let fast = (payload >> 32) as u32;
    if fast == 0
        && !vm
            .heap
            .array_buffers
            .get_raw(view.data)
            .is_some_and(|b| !b.is_detached())
    {
        return Value::EMPTY;
    }
    let src_len = view.length;
    let begin = if argc == 0 {
        0
    } else {
        let Some(b) = norm_rel_i32(first, src_len, 0) else {
            return Value::EMPTY;
        };
        b
    };
    let end = if argc < 2 || second.is_undefined() {
        src_len
    } else {
        let Some(e) = norm_rel_i32(second, src_len, src_len) else {
            return Value::EMPTY;
        };
        e.max(begin)
    };
    let new_length = end - begin;
    let Some(byte_offset) = begin
        .checked_mul(kind.elem_size())
        .and_then(|span| view.byte_offset.checked_add(span))
    else {
        return Value::EMPTY;
    };
    let new_raw = vm.heap.typed_arrays.alloc_raw(TypedArrayData {
        buffer: Some(buf),
        byte_offset,
        length: new_length,
        kind: view.kind,
        data: view.data,
    });
    let new_payload = if fast != 0 && byte_offset == 0 && new_length == src_len {
        u64::from(new_raw) | (u64::from(fast) << 32)
    } else {
        u64::from(new_raw)
    };
    let new_view = alloc_class0_payload(
        vm,
        ObjectKind::TypedArray,
        Some(expected_proto),
        new_payload,
        new_length,
    );
    Value::from_object(new_view)
}

/// Copies same-kind local TypedArray bytes directly via `copy_bytes_raw` without a temp `Vec`.
/// Packed views skip `typed_arrays` lookups; inline and subarray views use dedicated helpers.
#[inline(never)]
pub(super) fn set_window(vm: &mut Vm, window: usize, argc: u8) -> Value {
    if argc == 0 {
        return Value::EMPTY;
    }
    let (this, first, second) = if argc == 1 {
        let Some(&[this, first]) = vm.regs.get(window + 1..window + 3) else {
            return Value::EMPTY;
        };
        (this, first, Value::UNDEFINED)
    } else {
        let Some(&[this, first, second]) = vm.regs.get(window + 1..window + 4) else {
            return Value::EMPTY;
        };
        (this, first, second)
    };
    let offset = if argc < 2 || second.is_undefined() {
        0u32
    } else if let Some(int) = second.as_i32()
        && int >= 0
    {
        int as u32
    } else {
        return Value::EMPTY;
    };
    let (Some(dst_id), Some(src_id)) = (this.as_object(), first.as_object()) else {
        return Value::EMPTY;
    };
    let Some(&[dst_payload, dst_word3]) = vm.heap.cells.get(dst_id.raw() as usize + 1) else {
        return Value::EMPTY;
    };
    let Some(&[src_payload, src_word3]) = vm.heap.cells.get(src_id.raw() as usize + 1) else {
        return Value::EMPTY;
    };
    if ((dst_word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64
        || ((src_word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64
    {
        return Value::EMPTY;
    }
    let dst_fast = (dst_payload >> 32) as u32;
    let src_fast = (src_payload >> 32) as u32;
    let kind_code = (dst_fast & 0xF) as u8;
    if dst_fast != 0
        && src_fast != 0
        && (src_fast & 0xF) as u8 == kind_code
        && kind_code <= TYPED_FLOAT64
    {
        let dst_len = (dst_word3 >> 32) as u32;
        let src_len = (src_word3 >> 32) as u32;
        let Some(end) = offset.checked_add(src_len) else {
            return Value::EMPTY;
        };
        if end > dst_len {
            return Value::EMPTY;
        }
        let Some(kind) = Kind::from_code(kind_code) else {
            return Value::EMPTY;
        };
        let size = kind.elem_size() as usize;
        let ok = vm.heap.array_buffers.copy_bytes_raw(
            src_fast >> 4,
            0,
            dst_fast >> 4,
            offset as usize * size,
            src_len as usize * size,
        );
        return if ok { Value::UNDEFINED } else { Value::EMPTY };
    }
    if (dst_word3 | src_word3) & u64::from(crate::heap::FLAG_INLINE_TYPED) != 0 {
        return set_inline(
            vm,
            dst_id,
            dst_payload,
            dst_word3,
            src_id,
            src_payload,
            src_word3,
            offset,
        );
    }
    set_unpacked(
        vm,
        dst_payload as u32,
        dst_word3 as u16,
        src_payload as u32,
        src_word3 as u16,
        offset,
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn set_inline(
    vm: &mut Vm,
    dst_id: crate::value::ObjectId,
    dst_payload: u64,
    dst_word3: u64,
    src_id: crate::value::ObjectId,
    src_payload: u64,
    src_word3: u64,
    offset: u32,
) -> Value {
    let dst_inline = dst_word3 & u64::from(crate::heap::FLAG_INLINE_TYPED) != 0;
    let src_inline = src_word3 & u64::from(crate::heap::FLAG_INLINE_TYPED) != 0;
    if dst_inline && src_inline {
        let dst_code = ((dst_word3 >> 40) & 0xFF) as u8;
        let src_code = ((src_word3 >> 40) & 0xFF) as u8;
        if dst_code != src_code || dst_code > TYPED_FLOAT64 {
            return Value::EMPTY;
        }
        let dst_len = ((dst_word3 >> 32) & 0xFF) as u32;
        let src_len = ((src_word3 >> 32) & 0xFF) as u32;
        let Some(end) = offset.checked_add(src_len) else {
            return Value::EMPTY;
        };
        if end > dst_len {
            return Value::EMPTY;
        }
        let Some(kind) = Kind::from_code(dst_code) else {
            return Value::EMPTY;
        };
        let size = kind.elem_size() as usize;
        let byte_len = src_len as usize * size;
        let mut buf = [0u8; 64];
        vm.heap
            .inline_typed_read_bytes(src_id, &mut buf[..byte_len]);
        vm.heap
            .inline_typed_write_bytes(dst_id, offset as usize * size, &buf[..byte_len]);
        return Value::UNDEFINED;
    }
    if src_inline {
        let dst_fast = (dst_payload >> 32) as u32;
        let src_code = ((src_word3 >> 40) & 0xFF) as u8;
        if dst_fast == 0 || (dst_fast & 0xF) as u8 != src_code || src_code > TYPED_FLOAT64 {
            return Value::EMPTY;
        }
        let dst_len = (dst_word3 >> 32) as u32;
        let src_len = ((src_word3 >> 32) & 0xFF) as u32;
        let Some(end) = offset.checked_add(src_len) else {
            return Value::EMPTY;
        };
        if end > dst_len {
            return Value::EMPTY;
        }
        let Some(kind) = Kind::from_code(src_code) else {
            return Value::EMPTY;
        };
        let size = kind.elem_size() as usize;
        let byte_len = src_len as usize * size;
        let mut buf = [0u8; 64];
        vm.heap
            .inline_typed_read_bytes(src_id, &mut buf[..byte_len]);
        return match vm.heap.write_array_buffer_bytes(
            dst_fast >> 4,
            offset as usize * size,
            &buf[..byte_len],
        ) {
            Some(true) => Value::UNDEFINED,
            _ => Value::EMPTY,
        };
    }
    let src_fast = (src_payload >> 32) as u32;
    let dst_code = ((dst_word3 >> 40) & 0xFF) as u8;
    if src_fast == 0 || (src_fast & 0xF) as u8 != dst_code || dst_code > TYPED_FLOAT64 {
        return Value::EMPTY;
    }
    let dst_len = ((dst_word3 >> 32) & 0xFF) as u32;
    let src_len = (src_word3 >> 32) as u32;
    let Some(end) = offset.checked_add(src_len) else {
        return Value::EMPTY;
    };
    if end > dst_len {
        return Value::EMPTY;
    }
    let Some(kind) = Kind::from_code(dst_code) else {
        return Value::EMPTY;
    };
    let size = kind.elem_size() as usize;
    let byte_len = src_len as usize * size;
    if byte_len > 64 {
        return Value::EMPTY;
    }
    let mut buf = [0u8; 64];
    {
        let Some(src_buf) = vm.heap.array_buffers.get_raw(src_fast >> 4) else {
            return Value::EMPTY;
        };
        if !src_buf.is_local() {
            return Value::EMPTY;
        }
        let Some(committed) = src_buf.committed() else {
            return Value::EMPTY;
        };
        let copy_len = committed.len().min(byte_len);
        buf[..copy_len].copy_from_slice(&committed[..copy_len]);
    }
    vm.heap
        .inline_typed_write_bytes(dst_id, offset as usize * size, &buf[..byte_len]);
    Value::UNDEFINED
}

#[cold]
#[inline(never)]
fn set_unpacked(
    vm: &mut Vm,
    dst_raw: u32,
    dst_flags: u16,
    src_raw: u32,
    src_flags: u16,
    offset: u32,
) -> Value {
    if (dst_flags | src_flags) & VIEW_OOB != 0 {
        return Value::EMPTY;
    }
    let Some(&dst_view) = vm.heap.typed_arrays.get_raw(dst_raw) else {
        return Value::EMPTY;
    };
    let Some(&src_view) = vm.heap.typed_arrays.get_raw(src_raw) else {
        return Value::EMPTY;
    };
    if dst_view.kind != src_view.kind {
        return Value::EMPTY;
    }
    let Some(kind) = Kind::from_code(dst_view.kind) else {
        return Value::EMPTY;
    };
    let (Some(dst_buf), Some(src_buf)) = (dst_view.buffer, src_view.buffer) else {
        return Value::EMPTY;
    };
    if buffer_is_immutable(vm, dst_buf) {
        return Value::EMPTY;
    }
    if vm.heap.external.has_host_objects()
        && (external_buffer_handle(vm, dst_buf).is_some()
            || external_buffer_handle(vm, src_buf).is_some())
    {
        return Value::EMPTY;
    }
    let Some(end) = offset.checked_add(src_view.length) else {
        return Value::EMPTY;
    };
    if end > dst_view.length {
        return Value::EMPTY;
    }
    let size = kind.elem_size() as usize;
    let Some(byte_len) = (src_view.length as usize).checked_mul(size) else {
        return Value::EMPTY;
    };
    let Some(dst_start) = (offset as usize)
        .checked_mul(size)
        .and_then(|off| (dst_view.byte_offset as usize).checked_add(off))
    else {
        return Value::EMPTY;
    };
    let src_start = src_view.byte_offset as usize;
    let dst_live = vm
        .heap
        .array_buffers
        .get_raw(dst_view.data)
        .is_some_and(|b| {
            b.is_local()
                && (dst_view.length as usize)
                    .checked_mul(size)
                    .and_then(|span| (dst_view.byte_offset as usize).checked_add(span))
                    .is_some_and(|view_end| view_end <= b.len())
                && dst_start
                    .checked_add(byte_len)
                    .is_some_and(|end| end <= b.committed_len())
        });
    let src_live = vm
        .heap
        .array_buffers
        .get_raw(src_view.data)
        .is_some_and(|b| {
            b.is_local()
                && src_start
                    .checked_add(byte_len)
                    .is_some_and(|end| end <= b.len() && end <= b.committed_len())
        });
    if !dst_live || !src_live {
        return Value::EMPTY;
    }
    let ok = vm.heap.array_buffers.copy_bytes_raw(
        src_view.data,
        src_start,
        dst_view.data,
        dst_start,
        byte_len,
    );
    if ok { Value::UNDEFINED } else { Value::EMPTY }
}

fn fill_chunks<const N: usize>(span: &mut [u8], chunk: [u8; N]) {
    for slot in span.chunks_exact_mut(N) {
        slot.copy_from_slice(&chunk);
    }
}

/// Fills a packed mutable numeric TypedArray directly without `ta_fill` or `value_to_element`.
/// Unpacked, immutable, BigInt, or non-numeric arguments return `Value::EMPTY`.
#[inline(never)]
pub(super) fn fill(
    vm: &mut Vm,
    window: usize,
    argc: u8,
    this: Value,
    first: Value,
    second: Value,
) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let Some(&[payload, word3]) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return Value::EMPTY;
    };
    if ((word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64 {
        return Value::EMPTY;
    }
    let inline = word3 & u64::from(crate::heap::FLAG_INLINE_TYPED) != 0;
    let (kind_code, len) = if inline {
        (((word3 >> 40) & 0xFF) as u8, ((word3 >> 32) & 0xFF) as u32)
    } else {
        let fast = (payload >> 32) as u32;
        if fast == 0 {
            return Value::EMPTY;
        }
        ((fast & 0xF) as u8, (word3 >> 32) as u32)
    };
    if kind_code > TYPED_FLOAT64 {
        return Value::EMPTY;
    }
    let Some(kind) = Kind::from_code(kind_code) else {
        return Value::EMPTY;
    };
    let raw_bits = if let Some(int) = first.as_i32() {
        match kind {
            Kind::Int8 | Kind::Uint8 => u64::from(int as u8),
            Kind::Uint8Clamped => u64::from(int.clamp(0, 255) as u8),
            Kind::Int16 | Kind::Uint16 => u64::from(int as u16),
            Kind::Int32 | Kind::Uint32 => u64::from(int as u32),
            Kind::Float32 => u64::from((int as f32).to_bits()),
            Kind::Float64 => f64::from(int).to_bits(),
            _ => return Value::EMPTY,
        }
    } else if first.is_f64() {
        let Ok(bits) = number_bits(kind, first.as_f64_unchecked()) else {
            return Value::EMPTY;
        };
        bits
    } else {
        return Value::EMPTY;
    };
    let start = if argc < 2 || second.is_undefined() {
        0
    } else {
        let Some(s) = norm_rel_i32(second, len, 0) else {
            return Value::EMPTY;
        };
        s
    };
    let end = if argc < 3 {
        len
    } else {
        let third = vm.regs.get(window + 4).copied().unwrap_or(Value::UNDEFINED);
        let Some(e) = norm_rel_i32(third, len, len) else {
            return Value::EMPTY;
        };
        e
    };
    if start >= end {
        return this;
    }
    if !vm.try_charge_work(end - start) {
        return Value::EMPTY;
    }
    let size = kind.elem_size() as usize;
    let byte_start = start as usize * size;
    let byte_end = end as usize * size;
    if inline {
        vm.heap
            .inline_typed_fill(id, byte_start, byte_end, size, raw_bits);
        return this;
    }
    let fast = (payload >> 32) as u32;
    let Some(span) = vm
        .heap
        .array_buffers
        .bytes_raw_mut(fast >> 4)
        .and_then(|bytes| bytes.get_mut(byte_start..byte_end))
    else {
        return Value::EMPTY;
    };
    match size {
        1 => span.fill(raw_bits as u8),
        2 => fill_chunks(span, (raw_bits as u16).to_le_bytes()),
        4 => fill_chunks(span, (raw_bits as u32).to_le_bytes()),
        _ => fill_chunks(span, raw_bits.to_le_bytes()),
    }
    this
}

#[cfg(test)]
#[path = "typed_array_tests.rs"]
mod tests;
