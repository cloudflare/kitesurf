// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::typed_array::view::{FAST_DATA_VIEW, buffer_info, view_parts};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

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
