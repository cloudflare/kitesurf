// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::typed_array::view::{FAST_DATA_VIEW, buffer_info, buffer_is_immutable, view_parts};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, ops};

/// Returns the buffer, byte offset, and length of an ordinary in-bounds DataView. `None` leaves
/// detached, external, resizable, shared, tracking, or out-of-bounds views to the generic path.
#[cold]
#[inline(never)]
fn fast_data_view(vm: &Vm, this: Value) -> Option<(ObjectId, usize, usize)> {
    let id = this.as_object()?;
    let parts = view_parts(vm, id)?;
    if TypedArrayKind::from_code(parts.kind).is_some() || parts.tracking {
        return None;
    }
    let info = buffer_info(vm, parts.buffer)?;
    if info.detached || info.external.is_some() || info.resizable || info.growable || info.shared {
        return None;
    }
    let start = parts.byte_offset as usize;
    let length = parts.length as usize;
    if start.checked_add(length)? > info.len as usize {
        return None;
    }
    Some((parts.buffer, start, length))
}

/// Converts an offset that is already a number without calling any conversion code. Non-numbers
/// and offsets outside the range of `u32` return `None` so the function handles them itself.
#[inline]
fn fast_dv_offset(value: Value) -> Option<u32> {
    if let Some(int) = value.as_i32() {
        return u32::try_from(int).ok();
    }
    let number = value.as_f64()?;
    if number.is_nan() {
        return Some(0);
    }
    let trunc = number.trunc();
    if !(0.0..=f64::from(u32::MAX)).contains(&trunc) {
        return None;
    }
    Some(trunc as u32)
}

/// Extracts `(buffer_slot, byte_length)` from a packed plain DataView header in one cell read.
/// Returns `None` for non-DataViews, non-zero offsets, detached, immutable, or external views.
#[inline(always)]
fn packed_data_view(vm: &Vm, this: Value) -> Option<(u32, usize)> {
    let id = this.as_object()?;
    let &[payload, word3] = vm.heap.cells.get(id.raw() as usize + 1)?;
    if ((word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64 {
        return None;
    }
    let fast = (payload >> 32) as u32;
    if (fast & 0xF) != FAST_DATA_VIEW {
        return None;
    }
    Some((fast >> 4, (word3 >> 32) as usize))
}

/// Handles unpacked DataViews, float offsets, and non-boolean endianness out of line.
/// Shared by `dv_get_f64` and `dv_set_f64` so wasm-opt keeps it out of both hot paths.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dv_f64_slow(
    vm: &mut Vm,
    window: usize,
    this: Value,
    first: Value,
    second: Value,
    count: usize,
    is_set: bool,
) -> Value {
    let Some((buffer, start, length)) = fast_data_view(vm, this) else {
        return Value::EMPTY;
    };
    if is_set && buffer_is_immutable(vm, buffer) {
        return Value::EMPTY;
    }
    let Some(offset) = fast_dv_offset(first) else {
        return Value::EMPTY;
    };
    let offset = offset as usize;
    if offset.checked_add(8).is_none_or(|end| end > length) {
        return Value::EMPTY;
    }
    let Some(at) = start.checked_add(offset) else {
        return Value::EMPTY;
    };
    let Some(end) = at.checked_add(8) else {
        return Value::EMPTY;
    };
    let payload = vm.heap.header(buffer).payload as u32;
    if is_set {
        let Some(value) = second.as_f64() else {
            return Value::EMPTY;
        };
        let little = if count > 2 {
            let third = vm.regs.get(window + 4).copied().unwrap_or_default();
            ops::to_boolean(vm, third)
        } else {
            false
        };
        let raw = value.to_bits();
        let bytes = if little {
            raw.to_le_bytes()
        } else {
            raw.to_be_bytes()
        };
        let Some(mut data) = vm.heap.array_buffers.get_raw_mut_same_bytes(payload) else {
            return Value::EMPTY;
        };
        let Some(slot) = data.owned_mut().and_then(|bytes| bytes.get_mut(at..end)) else {
            return Value::EMPTY;
        };
        slot.copy_from_slice(&bytes);
        return Value::UNDEFINED;
    }
    let little = count > 1 && ops::to_boolean(vm, second);
    let Some(data) = vm.heap.array_buffers.get_raw(payload) else {
        return Value::EMPTY;
    };
    let Some(bytes) = data
        .owned()
        .and_then(|bytes| bytes.get(at..end))
        .and_then(|bytes| bytes.try_into().ok())
    else {
        return Value::EMPTY;
    };
    let raw = if little {
        u64::from_le_bytes(bytes)
    } else {
        u64::from_be_bytes(bytes)
    };
    Value::from_number(f64::from_bits(raw))
}

/// Reads a float64 from a packed in-bounds DataView with no shadow-stack spills.
/// Non-i32 offsets, non-boolean endianness, and unpacked views go to `dv_f64_slow`.
#[inline(never)]
pub(super) fn dv_get_f64(
    vm: &mut Vm,
    this: Value,
    first: Value,
    second: Value,
    count: usize,
) -> Value {
    let Some(offset) = first.as_i32().and_then(|n| u32::try_from(n).ok()) else {
        return dv_f64_slow(vm, 0, this, first, second, count, false);
    };
    let little = if count <= 1 {
        false
    } else if second.is_bool() {
        second.to_bits() == Value::TRUE.to_bits()
    } else {
        return dv_f64_slow(vm, 0, this, first, second, count, false);
    };
    let Some((data_slot, length)) = packed_data_view(vm, this) else {
        return dv_f64_slow(vm, 0, this, first, second, count, false);
    };
    let offset = offset as usize;
    let Some(end) = offset.checked_add(8) else {
        return Value::EMPTY;
    };
    if end > length {
        return Value::EMPTY;
    }
    let Some(data) = vm.heap.array_buffers.get_raw(data_slot) else {
        return Value::EMPTY;
    };
    let Some(bytes) = data
        .owned()
        .and_then(|bytes| bytes.get(offset..end))
        .and_then(|bytes| bytes.try_into().ok())
    else {
        return Value::EMPTY;
    };
    let raw = if little {
        u64::from_le_bytes(bytes)
    } else {
        u64::from_be_bytes(bytes)
    };
    Value::from_number(f64::from_bits(raw))
}

/// Writes a float64 to a packed in-bounds DataView with no shadow-stack spills.
/// Non-i32 offsets, non-boolean endianness, and unpacked views go to `dv_f64_slow`.
#[inline(never)]
pub(super) fn dv_set_f64(
    vm: &mut Vm,
    window: usize,
    this: Value,
    first: Value,
    second: Value,
    count: usize,
) -> Value {
    let Some(offset) = first.as_i32().and_then(|n| u32::try_from(n).ok()) else {
        return dv_f64_slow(vm, window, this, first, second, count, true);
    };
    let Some(value) = second.as_f64() else {
        return Value::EMPTY;
    };
    let little = if count <= 2 {
        false
    } else {
        let third = vm.regs.get(window + 4).copied().unwrap_or_default();
        if !third.is_bool() {
            return dv_f64_slow(vm, window, this, first, second, count, true);
        }
        third.to_bits() == Value::TRUE.to_bits()
    };
    let Some((data_slot, length)) = packed_data_view(vm, this) else {
        return dv_f64_slow(vm, window, this, first, second, count, true);
    };
    let offset = offset as usize;
    let Some(end) = offset.checked_add(8) else {
        return Value::EMPTY;
    };
    if end > length {
        return Value::EMPTY;
    }
    let raw = value.to_bits();
    let bytes = if little {
        raw.to_le_bytes()
    } else {
        raw.to_be_bytes()
    };
    let Some(mut data) = vm.heap.array_buffers.get_raw_mut_same_bytes(data_slot) else {
        return Value::EMPTY;
    };
    let Some(slot) = data
        .owned_mut()
        .and_then(|bytes| bytes.get_mut(offset..end))
    else {
        return Value::EMPTY;
    };
    slot.copy_from_slice(&bytes);
    Value::UNDEFINED
}

#[inline]
pub(super) fn dv_byte_length_id(vm: &Vm, id: ObjectId) -> Value {
    if let Some((_, length)) = packed_data_view(vm, Value::from_object(id)) {
        return Value::from_u32(length as u32);
    }
    let Some((_, _, length)) = fast_data_view(vm, Value::from_object(id)) else {
        return Value::EMPTY;
    };
    Value::from_u32(length as u32)
}

#[inline]
pub(super) fn ab_byte_length_id(vm: &Vm, id: ObjectId) -> Value {
    let Some(info) = buffer_info(vm, id) else {
        return Value::EMPTY;
    };
    if info.shared || info.external.is_some() {
        return Value::EMPTY;
    }
    if info.detached {
        Value::ZERO
    } else {
        Value::from_u32(info.len)
    }
}

#[cfg(test)]
#[path = "data_view_tests.rs"]
mod tests;
