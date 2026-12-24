// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Specialized dense-array search kernels for indexOf, includes, and lastIndexOf.

use crate::heap::{ElementsKind, Heap, ObjectKind};
use crate::string::{DYNAMIC_ID_OFFSET, JsStringData, StringArena, StringKind, Text};
use crate::value::{BigIntId, ShapeId, StringId, Value};
use crate::vm::Vm;

use super::IndexEqMode;

/// Result of a dense search in one word: `>= 0` found index, `-1` absent, `-2` bail.
/// Returning a single `i64` avoids shadow-stack sret spills in Wasm on short searches.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct DenseHit(i64);

impl DenseHit {
    pub(crate) const NOT_FOUND: Self = Self(-1);
    pub(crate) const BAIL: Self = Self(-2);

    #[inline(always)]
    pub(crate) const fn found(index: u32) -> Self {
        Self(index as i64)
    }

    #[inline(always)]
    pub(crate) const fn index(self) -> Option<u32> {
        if self.0 >= 0 {
            Some(self.0 as u32)
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) const fn is_bail(self) -> bool {
        self.0 == Self::BAIL.0
    }
}

/// Keeps `Result<(), JsError>` and its drop glue out of the shortcut stack frame.
/// Unbounded runs (`fuel == u64::MAX`) skip this call with a single comparison.
#[cold]
#[inline(never)]
fn charge_search_work(vm: &mut Vm, visited: u32) -> bool {
    vm.charge_work(u64::from(visited)).is_ok()
}

#[inline(always)]
fn dense_index_value(index: u32) -> Value {
    debug_assert!(index <= i32::MAX as u32);
    Value::from_i32(index as i32)
}

pub(crate) fn search_shortcut_fwd(
    vm: &mut Vm,
    array: Value,
    wanted: Value,
    mode: IndexEqMode,
) -> Value {
    let Some(id) = array.as_object() else {
        return Value::EMPTY;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return Value::EMPTY;
    }
    let Some(elements) = header.elements else {
        return match mode {
            IndexEqMode::StrictEq => Value::from_i32(-1),
            IndexEqMode::SameValueZero => Value::FALSE,
        };
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return Value::EMPTY;
    };
    let (len, hit) = match kind {
        ElementsKind::Empty => {
            return match mode {
                IndexEqMode::StrictEq => Value::from_i32(-1),
                IndexEqMode::SameValueZero => Value::FALSE,
            };
        }
        ElementsKind::Sparse(_) => return Value::EMPTY,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => return Value::EMPTY,
        ElementsKind::PackedI32(data) => (data.len() as u32, search_i32_fwd(data, wanted, 0)),
        ElementsKind::PackedF64(data) => (data.len() as u32, search_f64_fwd(data, wanted, 0, mode)),
        ElementsKind::PackedValues(data) => {
            let len = data.len() as u32;
            let proto_clear = crate::vm::inherits_no_index(vm, header.proto);
            let Some(ElementsKind::PackedValues(data)) = vm.heap.elements.get(elements) else {
                return Value::EMPTY;
            };
            (
                len,
                search_values_fwd(&vm.heap, data, wanted, 0, mode, proto_clear),
            )
        }
    };
    if hit.is_bail() {
        return Value::EMPTY;
    }
    let visited = hit.index().map_or(len, |i| i + 1);
    if vm.fuel != u64::MAX && !charge_search_work(vm, visited) {
        return Value::EMPTY;
    }
    match mode {
        IndexEqMode::StrictEq => hit.index().map_or(Value::from_i32(-1), dense_index_value),
        IndexEqMode::SameValueZero => {
            if hit.index().is_some() {
                Value::TRUE
            } else {
                Value::FALSE
            }
        }
    }
}

pub(crate) fn search_shortcut_rev(vm: &mut Vm, array: Value, wanted: Value) -> Value {
    let Some(id) = array.as_object() else {
        return Value::EMPTY;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return Value::EMPTY;
    }
    let Some(elements) = header.elements else {
        return Value::from_i32(-1);
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return Value::EMPTY;
    };
    let len = kind.len();
    let hit = match kind {
        ElementsKind::Empty => return Value::from_i32(-1),
        ElementsKind::Sparse(_) => return Value::EMPTY,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => return Value::EMPTY,
        _ if len == 0 => return Value::from_i32(-1),
        ElementsKind::PackedI32(data) => search_i32_rev(data, wanted, len - 1),
        ElementsKind::PackedF64(data) => search_f64_rev(data, wanted, len - 1),
        ElementsKind::PackedValues(_) => {
            let proto_clear = crate::vm::inherits_no_index(vm, header.proto);
            let Some(ElementsKind::PackedValues(data)) = vm.heap.elements.get(elements) else {
                return Value::EMPTY;
            };
            search_values_rev(&vm.heap, data, wanted, len - 1, proto_clear)
        }
    };
    if hit.is_bail() {
        return Value::EMPTY;
    }
    let visited = hit.index().map_or(len, |i| len - i);
    if vm.fuel != u64::MAX && !charge_search_work(vm, visited) {
        return Value::EMPTY;
    }
    hit.index().map_or(Value::from_i32(-1), dense_index_value)
}

pub(crate) fn search_dense_fwd(
    vm: &mut Vm,
    target: Value,
    search: Value,
    from: u64,
    len: u64,
    mode: IndexEqMode,
) -> DenseHit {
    let Some(id) = target.as_object() else {
        return DenseHit::BAIL;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return DenseHit::BAIL;
    }
    let Ok(from) = u32::try_from(from) else {
        return DenseHit::BAIL;
    };
    let Some(elements) = header.elements else {
        return if len == 0 {
            DenseHit::NOT_FOUND
        } else {
            DenseHit::BAIL
        };
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return DenseHit::BAIL;
    };
    if u64::from(kind.len()) != len {
        return DenseHit::BAIL;
    }
    match kind {
        ElementsKind::Empty => DenseHit::NOT_FOUND,
        ElementsKind::Sparse(_) => DenseHit::BAIL,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => DenseHit::BAIL,
        ElementsKind::PackedI32(data) => search_i32_fwd(data, search, from),
        ElementsKind::PackedF64(data) => search_f64_fwd(data, search, from, mode),
        ElementsKind::PackedValues(_) => {
            let proto_clear = crate::vm::inherits_no_index(vm, header.proto);
            let Some(ElementsKind::PackedValues(data)) = vm.heap.elements.get(elements) else {
                return DenseHit::BAIL;
            };
            search_values_fwd(&vm.heap, data, search, from, mode, proto_clear)
        }
    }
}

pub(crate) fn search_dense_rev(
    vm: &mut Vm,
    target: Value,
    search: Value,
    start: u64,
    len: u64,
) -> DenseHit {
    let Some(id) = target.as_object() else {
        return DenseHit::BAIL;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return DenseHit::BAIL;
    }
    let Ok(start) = u32::try_from(start) else {
        return DenseHit::BAIL;
    };
    let Some(elements) = header.elements else {
        return if len == 0 {
            DenseHit::NOT_FOUND
        } else {
            DenseHit::BAIL
        };
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return DenseHit::BAIL;
    };
    if u64::from(kind.len()) != len {
        return DenseHit::BAIL;
    }
    let max = kind.len();
    if max == 0 {
        return DenseHit::NOT_FOUND;
    }
    let end = start.min(max - 1);
    match kind {
        ElementsKind::Empty => DenseHit::NOT_FOUND,
        ElementsKind::Sparse(_) => DenseHit::BAIL,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => DenseHit::BAIL,
        ElementsKind::PackedI32(data) => search_i32_rev(data, search, end),
        ElementsKind::PackedF64(data) => search_f64_rev(data, search, end),
        ElementsKind::PackedValues(_) => {
            let proto_clear = crate::vm::inherits_no_index(vm, header.proto);
            let Some(ElementsKind::PackedValues(data)) = vm.heap.elements.get(elements) else {
                return DenseHit::BAIL;
            };
            search_values_rev(&vm.heap, data, search, end, proto_clear)
        }
    }
}

pub(super) fn index_of_dense_pure(
    elements: &ElementsKind,
    target: Value,
    from: u32,
    mode: IndexEqMode,
) -> Option<u32> {
    if target.is_empty() {
        return None;
    }
    match elements {
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
        ElementsKind::PackedI32(data) => search_i32_fwd(data, target, from).index(),
        ElementsKind::PackedF64(data) => search_f64_fwd(data, target, from, mode).index(),
        ElementsKind::InlineI32 { len, data } => {
            let data = ElementsKind::inline_i32_slice(*len, data);
            search_i32_fwd(data, target, from).index()
        }
        ElementsKind::InlineValue(v) => {
            let slice = core::slice::from_ref(v).get(from as usize..)?;
            let found = if target.is_number() {
                find_number_fwd(slice, target, mode)
            } else {
                find_u64_fwd(slice, target.to_bits())
            };
            found.map(|rel| from + rel as u32)
        }
        ElementsKind::PackedValues(data) => {
            let slice = data.get(from as usize..)?;
            let found = if target.is_number() {
                find_number_fwd(slice, target, mode)
            } else {
                find_u64_fwd(slice, target.to_bits())
            };
            found.map(|rel| from + rel as u32)
        }
    }
}

#[inline(always)]
fn target_as_i32(target: Value) -> Option<i32> {
    if let Some(int) = target.as_i32() {
        return Some(int);
    }
    if !target.is_f64() {
        return None;
    }
    let float = target.as_f64_unchecked();
    let int = float as i32;
    (f64::from(int) == float).then_some(int)
}

enum NumTarget {
    Zero,
    Int(i32),
    Float(f64),
    NaN,
}

fn classify_number(target: Value) -> NumTarget {
    if let Some(int) = target.as_i32() {
        return if int == 0 {
            NumTarget::Zero
        } else {
            NumTarget::Int(int)
        };
    }
    let float = target.as_f64_unchecked();
    if float.is_nan() {
        return NumTarget::NaN;
    }
    let int = float as i32;
    if f64::from(int) == float {
        if int == 0 {
            NumTarget::Zero
        } else {
            NumTarget::Int(int)
        }
    } else {
        NumTarget::Float(float)
    }
}

#[inline(always)]
fn search_i32_fwd(data: &[i32], target: Value, from: u32) -> DenseHit {
    let Some(needle) = target_as_i32(target) else {
        return DenseHit::NOT_FOUND;
    };
    let Some(slice) = data.get(from as usize..) else {
        return DenseHit::NOT_FOUND;
    };
    find_i32_fwd(slice, needle).map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(from + rel as u32)
    })
}

#[inline(always)]
fn search_i32_rev(data: &[i32], target: Value, end: u32) -> DenseHit {
    let Some(needle) = target_as_i32(target) else {
        return DenseHit::NOT_FOUND;
    };
    let Some(slice) = data.get(..=end as usize) else {
        return DenseHit::NOT_FOUND;
    };
    find_i32_rev(slice, needle).map_or(DenseHit::NOT_FOUND, |idx| DenseHit::found(idx as u32))
}

#[inline(never)]
fn search_f64_fwd(data: &[f64], target: Value, from: u32, mode: IndexEqMode) -> DenseHit {
    let Some(number) = target.as_f64() else {
        return DenseHit::NOT_FOUND;
    };
    let Some(slice) = data.get(from as usize..) else {
        return DenseHit::NOT_FOUND;
    };
    if number.is_nan() {
        if mode == IndexEqMode::StrictEq {
            return DenseHit::NOT_FOUND;
        }
        return slice
            .iter()
            .position(|value| value.is_nan())
            .map_or(DenseHit::NOT_FOUND, |rel| {
                DenseHit::found(from + rel as u32)
            });
    }
    find_f64_fwd(slice, number).map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(from + rel as u32)
    })
}

#[inline(never)]
fn search_f64_rev(data: &[f64], target: Value, end: u32) -> DenseHit {
    let Some(number) = target.as_f64() else {
        return DenseHit::NOT_FOUND;
    };
    if number.is_nan() {
        return DenseHit::NOT_FOUND;
    }
    let Some(slice) = data.get(..=end as usize) else {
        return DenseHit::NOT_FOUND;
    };
    find_f64_rev(slice, number).map_or(DenseHit::NOT_FOUND, |idx| DenseHit::found(idx as u32))
}

#[inline(never)]
fn search_values_fwd(
    heap: &Heap,
    data: &[Value],
    target: Value,
    from: u32,
    mode: IndexEqMode,
    proto_clear: bool,
) -> DenseHit {
    let Some(slice) = data.get(from as usize..) else {
        return DenseHit::NOT_FOUND;
    };
    let found = if target.is_number() {
        find_number_fwd(slice, target, mode)
    } else if let Some(id) = target.as_string() {
        find_string_fwd(&heap.strings, slice, target, id)
    } else if let Some(id) = target.as_bigint() {
        find_bigint_fwd(heap, slice, target, id)
    } else if mode == IndexEqMode::SameValueZero && proto_clear && target.is_undefined() {
        find_u64_pair_fwd(slice, Value::UNDEFINED.to_bits(), Value::EMPTY.to_bits())
    } else {
        find_u64_fwd(slice, target.to_bits())
    };
    if !proto_clear {
        let prefix = found.and_then(|rel| slice.get(..rel)).unwrap_or(slice);
        if find_u64_fwd(prefix, Value::EMPTY.to_bits()).is_some() {
            return DenseHit::BAIL;
        }
    }
    found.map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(from + rel as u32)
    })
}

#[inline(never)]
fn search_values_rev(
    heap: &Heap,
    data: &[Value],
    target: Value,
    end: u32,
    proto_clear: bool,
) -> DenseHit {
    let Some(slice) = data.get(..=end as usize) else {
        return DenseHit::NOT_FOUND;
    };
    let found = if target.is_number() {
        find_number_rev(slice, target)
    } else if let Some(id) = target.as_string() {
        find_string_rev(&heap.strings, slice, target, id)
    } else if let Some(id) = target.as_bigint() {
        find_bigint_rev(heap, slice, target, id)
    } else {
        find_u64_rev(slice, target.to_bits())
    };
    if !proto_clear {
        let suffix = found.and_then(|idx| slice.get(idx + 1..)).unwrap_or(slice);
        if find_u64_fwd(suffix, Value::EMPTY.to_bits()).is_some() {
            return DenseHit::BAIL;
        }
    }
    found.map_or(DenseHit::NOT_FOUND, |idx| DenseHit::found(idx as u32))
}

#[inline(never)]
fn find_number_fwd(slice: &[Value], target: Value, mode: IndexEqMode) -> Option<usize> {
    match classify_number(target) {
        NumTarget::Zero => find_zero_fwd(slice),
        NumTarget::Int(int) => find_u64_pair_fwd(
            slice,
            Value::from_i32(int).to_bits(),
            f64::from(int).to_bits(),
        ),
        NumTarget::Float(float) => find_u64_fwd(slice, float.to_bits()),
        NumTarget::NaN => {
            if mode == IndexEqMode::SameValueZero {
                slice
                    .iter()
                    .position(|value| value.is_f64() && value.as_f64_unchecked().is_nan())
            } else {
                None
            }
        }
    }
}

#[inline(never)]
fn find_number_rev(slice: &[Value], target: Value) -> Option<usize> {
    match classify_number(target) {
        NumTarget::Zero => find_zero_rev(slice),
        NumTarget::Int(int) => find_u64_pair_rev(
            slice,
            Value::from_i32(int).to_bits(),
            f64::from(int).to_bits(),
        ),
        NumTarget::Float(float) => find_u64_rev(slice, float.to_bits()),
        NumTarget::NaN => None,
    }
}

fn is_zero_value(value: Value) -> bool {
    let bits = value.to_bits();
    bits == Value::ZERO.to_bits() || (bits & 0x7FFF_FFFF_FFFF_FFFF) == 0
}

fn find_zero_fwd(slice: &[Value]) -> Option<usize> {
    slice.iter().position(|value| is_zero_value(*value))
}

fn find_zero_rev(slice: &[Value]) -> Option<usize> {
    slice.iter().rposition(|value| is_zero_value(*value))
}

fn same_flat_text(left: Text<'_>, right: Text<'_>) -> bool {
    match (left, right) {
        (Text::Latin1(a), Text::Latin1(b)) => a == b,
        (Text::Utf16(a), Text::Utf16(b)) => a == b,
        (Text::Latin1(a), Text::Utf16(b)) => {
            a.iter().map(|&unit| u16::from(unit)).eq(b.iter().copied())
        }
        (Text::Utf16(a), Text::Latin1(b)) => {
            a.iter().copied().eq(b.iter().map(|&unit| u16::from(unit)))
        }
    }
}

#[inline(always)]
fn string_len(kind: &StringKind) -> u32 {
    match kind {
        StringKind::Ascii(text) => text.len() as u32,
        StringKind::Latin1(bytes) => bytes.len() as u32,
        StringKind::Utf16(units) => units.len() as u32,
        StringKind::Slice { len, .. } | StringKind::Rope { len, .. } => *len,
    }
}
#[cold]
#[inline(never)]
fn string_matches_data(
    strings: &StringArena,
    data: &JsStringData,
    other_id: StringId,
    target_id: StringId,
    target_hash: u32,
    target_text: Option<Text<'_>>,
) -> bool {
    if target_hash != 0 && data.hash != 0 && data.hash != target_hash {
        return false;
    }
    if let Some(Text::Latin1(left)) = target_text {
        return match &data.kind {
            StringKind::Ascii(text) => left == text.as_bytes(),
            StringKind::Latin1(bytes) => left == &**bytes,
            _ => strings.text(other_id).map_or_else(
                || strings.same_text(other_id, target_id),
                |right| same_flat_text(Text::Latin1(left), right),
            ),
        };
    }
    match (target_text, strings.text(other_id)) {
        (Some(left), Some(right)) => same_flat_text(left, right),
        _ => strings.same_text(other_id, target_id),
    }
}
#[cold]
#[inline(never)]
fn static_string_matches(
    strings: &StringArena,
    other_id: StringId,
    target_id: StringId,
    target_len: u32,
) -> bool {
    target_id.is_gc_managed()
        && target_len == u32::from(other_id.0 != 0)
        && strings.same_text(other_id, target_id)
}
#[inline(never)]
fn find_string_fwd(
    strings: &StringArena,
    slice: &[Value],
    target: Value,
    target_id: StringId,
) -> Option<usize> {
    let target_bits = target.to_bits();
    let target_len = strings.len(target_id);
    let target_hash = strings.get(target_id).map_or(0, |data| data.hash);
    let target_text = strings.text(target_id);
    let slots = strings.dynamic.slots_slice();
    for (offset, &value) in slice.iter().enumerate() {
        if value.to_bits() == target_bits {
            return Some(offset);
        }
        let Some(other_id) = value.as_string() else {
            continue;
        };
        let raw = other_id.0.wrapping_sub(DYNAMIC_ID_OFFSET) as usize;
        if let Some(Some(data)) = slots.get(raw) {
            if string_len(&data.kind) == target_len
                && string_matches_data(strings, data, other_id, target_id, target_hash, target_text)
            {
                return Some(offset);
            }
        } else if target_len <= 1 && static_string_matches(strings, other_id, target_id, target_len)
        {
            return Some(offset);
        }
    }
    None
}
#[inline(never)]
fn find_string_rev(
    strings: &StringArena,
    slice: &[Value],
    target: Value,
    target_id: StringId,
) -> Option<usize> {
    let target_bits = target.to_bits();
    let target_len = strings.len(target_id);
    let target_hash = strings.get(target_id).map_or(0, |data| data.hash);
    let target_text = strings.text(target_id);
    let slots = strings.dynamic.slots_slice();
    for (offset, &value) in slice.iter().enumerate().rev() {
        if value.to_bits() == target_bits {
            return Some(offset);
        }
        let Some(other_id) = value.as_string() else {
            continue;
        };
        let raw = other_id.0.wrapping_sub(DYNAMIC_ID_OFFSET) as usize;
        if let Some(Some(data)) = slots.get(raw) {
            if string_len(&data.kind) == target_len
                && string_matches_data(strings, data, other_id, target_id, target_hash, target_text)
            {
                return Some(offset);
            }
        } else if target_len <= 1 && static_string_matches(strings, other_id, target_id, target_len)
        {
            return Some(offset);
        }
    }
    None
}

#[inline(never)]
fn find_bigint_fwd(
    heap: &Heap,
    slice: &[Value],
    target: Value,
    target_id: BigIntId,
) -> Option<usize> {
    let target_bits = target.to_bits();
    let target_val = heap.bigint(target_id);
    for (offset, &value) in slice.iter().enumerate() {
        if value.to_bits() == target_bits {
            return Some(offset);
        }
        if let Some(other_id) = value.as_bigint()
            && heap.bigint(other_id) == target_val
        {
            return Some(offset);
        }
    }
    None
}

#[inline(never)]
fn find_bigint_rev(
    heap: &Heap,
    slice: &[Value],
    target: Value,
    target_id: BigIntId,
) -> Option<usize> {
    let target_bits = target.to_bits();
    let target_val = heap.bigint(target_id);
    for (offset, &value) in slice.iter().enumerate().rev() {
        if value.to_bits() == target_bits {
            return Some(offset);
        }
        if let Some(other_id) = value.as_bigint()
            && heap.bigint(other_id) == target_val
        {
            return Some(offset);
        }
    }
    None
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_u64_fwd(slice: &[Value], target: u64) -> Option<usize> {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle = u64x2(target, target);
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        let first = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
        let second = u64x2(chunk[2].to_bits(), chunk[3].to_bits());
        let eq0 = i64x2_eq(first, needle);
        let eq1 = i64x2_eq(second, needle);
        if v128_any_true(v128_or(eq0, eq1)) {
            let mask = u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2);
            return Some(index * 4 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .enumerate()
        .find(|(_, value)| value.to_bits() == target)
        .map(|(offset, _)| base + offset)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_u64_fwd(slice: &[Value], target: u64) -> Option<usize> {
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        if let Some(lane) = chunk.iter().position(|value| value.to_bits() == target) {
            return Some(index * 4 + lane);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .position(|value| value.to_bits() == target)
        .map(|offset| base + offset)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_u64_rev(slice: &[Value], target: u64) -> Option<usize> {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle = u64x2(target, target);
    let (chunks, tail) = slice.as_chunks::<4>();
    let base = chunks.len() * 4;
    if let Some(offset) = tail.iter().rposition(|value| value.to_bits() == target) {
        return Some(base + offset);
    }
    for (index, chunk) in chunks.iter().enumerate().rev() {
        let first = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
        let second = u64x2(chunk[2].to_bits(), chunk[3].to_bits());
        let eq0 = i64x2_eq(first, needle);
        let eq1 = i64x2_eq(second, needle);
        if v128_any_true(v128_or(eq0, eq1)) {
            let mask = u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2);
            return Some(index * 4 + mask.ilog2() as usize);
        }
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_u64_rev(slice: &[Value], target: u64) -> Option<usize> {
    let (chunks, tail) = slice.as_chunks::<4>();
    let base = chunks.len() * 4;
    if let Some(offset) = tail.iter().rposition(|value| value.to_bits() == target) {
        return Some(base + offset);
    }
    for (index, chunk) in chunks.iter().enumerate().rev() {
        if let Some(lane) = chunk.iter().rposition(|value| value.to_bits() == target) {
            return Some(index * 4 + lane);
        }
    }
    None
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle_a = u64x2(a, a);
    let needle_b = u64x2(b, b);
    let (chunks, tail) = slice.as_chunks::<2>();
    for (index, chunk) in chunks.iter().enumerate() {
        let value = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
        let eq = v128_or(i64x2_eq(value, needle_a), i64x2_eq(value, needle_b));
        if v128_any_true(eq) {
            let mask = u32::from(i64x2_bitmask(eq));
            return Some(index * 2 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 2;
    tail.iter()
        .position(|value| value.to_bits() == a || value.to_bits() == b)
        .map(|offset| base + offset)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    slice.iter().enumerate().find_map(|(offset, value)| {
        let bits = value.to_bits();
        (bits == a || bits == b).then_some(offset)
    })
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_u64_pair_rev(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle_a = u64x2(a, a);
    let needle_b = u64x2(b, b);
    let (chunks, tail) = slice.as_chunks::<2>();
    let base = chunks.len() * 2;
    if let Some(offset) = tail
        .iter()
        .rposition(|value| value.to_bits() == a || value.to_bits() == b)
    {
        return Some(base + offset);
    }
    for (index, chunk) in chunks.iter().enumerate().rev() {
        let value = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
        let eq = v128_or(i64x2_eq(value, needle_a), i64x2_eq(value, needle_b));
        if v128_any_true(eq) {
            let mask = u32::from(i64x2_bitmask(eq));
            return Some(index * 2 + mask.ilog2() as usize);
        }
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_u64_pair_rev(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    slice.iter().enumerate().rev().find_map(|(offset, value)| {
        let bits = value.to_bits();
        (bits == a || bits == b).then_some(offset)
    })
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn find_i32_fwd(slice: &[i32], needle: i32) -> Option<usize> {
    use core::arch::wasm32::{i32x4, i32x4_bitmask, i32x4_eq, i32x4_splat};
    let target = i32x4_splat(needle);
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        let value = i32x4(chunk[0], chunk[1], chunk[2], chunk[3]);
        let mask = u32::from(i32x4_bitmask(i32x4_eq(value, target)));
        if mask != 0 {
            return Some(index * 4 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .position(|value| *value == needle)
        .map(|offset| base + offset)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn find_i32_fwd(slice: &[i32], needle: i32) -> Option<usize> {
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        if let Some(lane) = chunk.iter().position(|value| *value == needle) {
            return Some(index * 4 + lane);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .position(|value| *value == needle)
        .map(|offset| base + offset)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn find_i32_rev(slice: &[i32], needle: i32) -> Option<usize> {
    use core::arch::wasm32::{i32x4, i32x4_bitmask, i32x4_eq, i32x4_splat};
    let target = i32x4_splat(needle);
    let (chunks, tail) = slice.as_chunks::<4>();
    let base = chunks.len() * 4;
    if let Some(offset) = tail.iter().rposition(|value| *value == needle) {
        return Some(base + offset);
    }
    for (index, chunk) in chunks.iter().enumerate().rev() {
        let value = i32x4(chunk[0], chunk[1], chunk[2], chunk[3]);
        let mask = u32::from(i32x4_bitmask(i32x4_eq(value, target)));
        if mask != 0 {
            return Some(index * 4 + mask.ilog2() as usize);
        }
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn find_i32_rev(slice: &[i32], needle: i32) -> Option<usize> {
    let (chunks, tail) = slice.as_chunks::<4>();
    let base = chunks.len() * 4;
    if let Some(offset) = tail.iter().rposition(|value| *value == needle) {
        return Some(base + offset);
    }
    for (index, chunk) in chunks.iter().enumerate().rev() {
        if let Some(lane) = chunk.iter().rposition(|value| *value == needle) {
            return Some(index * 4 + lane);
        }
    }
    None
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_f64_fwd(slice: &[f64], needle: f64) -> Option<usize> {
    use core::arch::wasm32::{f64x2, f64x2_eq, f64x2_splat, i64x2_bitmask, v128_any_true, v128_or};
    let target = f64x2_splat(needle);
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        let first = f64x2(chunk[0], chunk[1]);
        let second = f64x2(chunk[2], chunk[3]);
        let eq0 = f64x2_eq(first, target);
        let eq1 = f64x2_eq(second, target);
        if v128_any_true(v128_or(eq0, eq1)) {
            let mask = u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2);
            return Some(index * 4 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .position(|value| *value == needle)
        .map(|offset| base + offset)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_f64_fwd(slice: &[f64], needle: f64) -> Option<usize> {
    slice
        .iter()
        .enumerate()
        .find_map(|(offset, value)| (*value == needle).then_some(offset))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_f64_rev(slice: &[f64], needle: f64) -> Option<usize> {
    use core::arch::wasm32::{f64x2, f64x2_eq, f64x2_splat, i64x2_bitmask, v128_any_true, v128_or};
    let target = f64x2_splat(needle);
    let (chunks, tail) = slice.as_chunks::<4>();
    let base = chunks.len() * 4;
    if let Some(offset) = tail.iter().rposition(|value| *value == needle) {
        return Some(base + offset);
    }
    for (index, chunk) in chunks.iter().enumerate().rev() {
        let first = f64x2(chunk[0], chunk[1]);
        let second = f64x2(chunk[2], chunk[3]);
        let eq0 = f64x2_eq(first, target);
        let eq1 = f64x2_eq(second, target);
        if v128_any_true(v128_or(eq0, eq1)) {
            let mask = u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2);
            return Some(index * 4 + mask.ilog2() as usize);
        }
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_f64_rev(slice: &[f64], needle: f64) -> Option<usize> {
    slice
        .iter()
        .enumerate()
        .rev()
        .find_map(|(offset, value)| (*value == needle).then_some(offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_values_matches_mixed_int_and_float_boxes() {
        let vals = ElementsKind::PackedValues(vec![
            Value::from_f64(42.0),
            Value::from_f64(-0.0),
            Value::from_i32(0),
            Value::from_i32(42),
            Value::from_f64(f64::NAN),
            Value::EMPTY,
        ]);
        let strict = IndexEqMode::StrictEq;
        let same = IndexEqMode::SameValueZero;
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_i32(42), 0, strict),
            Some(0)
        );
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_i32(42), 1, strict),
            Some(3)
        );
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_f64(42.0), 1, strict),
            Some(3)
        );
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_i32(0), 0, strict),
            Some(1)
        );
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_f64(-0.0), 2, strict),
            Some(2)
        );
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_f64(f64::NAN), 0, strict),
            None
        );
        assert_eq!(
            index_of_dense_pure(&vals, Value::from_f64(f64::NAN), 0, same),
            Some(4)
        );
        assert_eq!(index_of_dense_pure(&vals, Value::EMPTY, 0, same), None);
    }
}
