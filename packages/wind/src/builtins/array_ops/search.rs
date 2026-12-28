// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Specialized dense-array search kernels for indexOf, includes, and lastIndexOf.

use crate::heap::{DenseView, ElementsKind, Heap, ObjectKind};
use crate::string::{DYNAMIC_ID_OFFSET, JsStringData, StringArena, Text};
use crate::value::{BigIntId, ElementsId, ObjectId, ShapeId, StringId, Value};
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

#[inline(always)]
fn dense_index_value(index: u32) -> Value {
    debug_assert!(index <= i32::MAX as u32);
    Value::from_i32(index as i32)
}

#[inline(always)]
fn found_index(found: Option<usize>) -> i32 {
    match found {
        Some(index) => {
            debug_assert!(index <= i32::MAX as usize);
            index as i32
        }
        None => -1,
    }
}

/// Bounds a dense slice for a direction: `[bound..]` forward, `[..=bound]` reverse.
#[inline(always)]
fn bound_slice<T>(data: &[T], bound: u32, rev: bool) -> Option<&[T]> {
    if rev {
        data.get(..=bound as usize)
    } else {
        data.get(bound as usize..)
    }
}

/// Dense shortcut search: `None` bails to the generic path, `Some` carries the hit.
#[inline(always)]
fn shortcut_search<const REV: bool>(
    vm: &mut Vm,
    array: Value,
    wanted: Value,
    mode: IndexEqMode,
) -> Option<DenseHit> {
    let id = array.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some(DenseHit::NOT_FOUND);
    };
    let kind = vm.heap.elements.get(elements)?;
    let len = kind.len();
    let bound = if REV { len.saturating_sub(1) } else { 0 };
    let hit = match kind.as_dense()? {
        DenseView::Empty => return Some(DenseHit::NOT_FOUND),
        DenseView::I32(data) => search_i32::<REV>(data, wanted, bound),
        DenseView::F64(data) => search_f64::<REV>(data, wanted, bound, mode),
        DenseView::Values(data) => {
            let single = data.len() == 1 && !data[0].is_empty();
            search_values::<REV>(vm, elements, wanted, bound, mode, header.proto, single)
        }
    };
    if hit.is_bail() {
        return None;
    }
    let visited = if let Some(index) = hit.index() {
        if REV { len - index } else { index + 1 }
    } else {
        len
    };
    if !vm.try_charge_work(visited) {
        return None;
    }
    Some(hit)
}

pub(crate) fn search_shortcut_fwd(
    vm: &mut Vm,
    array: Value,
    wanted: Value,
    mode: IndexEqMode,
) -> Value {
    let Some(hit) = shortcut_search::<false>(vm, array, wanted, mode) else {
        return Value::EMPTY;
    };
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
    let Some(hit) = shortcut_search::<true>(vm, array, wanted, IndexEqMode::StrictEq) else {
        return Value::EMPTY;
    };
    hit.index().map_or(Value::from_i32(-1), dense_index_value)
}

/// Shared dense search body; `bound` is the start index forward and the end index reverse.
fn dense_search<const REV: bool>(
    vm: &mut Vm,
    target: Value,
    search: Value,
    bound: u64,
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
    let Ok(bound) = u32::try_from(bound) else {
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
    if REV && max == 0 {
        return DenseHit::NOT_FOUND;
    }
    let bound = if REV { bound.min(max - 1) } else { bound };
    match kind.as_dense() {
        Some(DenseView::Empty) => DenseHit::NOT_FOUND,
        Some(DenseView::I32(data)) => search_i32::<REV>(data, search, bound),
        Some(DenseView::F64(data)) => search_f64::<REV>(data, search, bound, mode),
        Some(DenseView::Values(data)) => {
            let single = data.len() == 1 && !data[0].is_empty();
            search_values::<REV>(vm, elements, search, bound, mode, header.proto, single)
        }
        None => DenseHit::BAIL,
    }
}

pub(crate) fn search_dense_fwd(
    vm: &mut Vm,
    target: Value,
    search: Value,
    from: u64,
    len: u64,
    mode: IndexEqMode,
) -> DenseHit {
    dense_search::<false>(vm, target, search, from, len, mode)
}

pub(crate) fn search_dense_rev(
    vm: &mut Vm,
    target: Value,
    search: Value,
    start: u64,
    len: u64,
) -> DenseHit {
    dense_search::<true>(vm, target, search, start, len, IndexEqMode::StrictEq)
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
    match elements.as_dense()? {
        DenseView::Empty => None,
        DenseView::I32(data) => search_i32::<false>(data, target, from).index(),
        DenseView::F64(data) => search_f64::<false>(data, target, from, mode).index(),
        DenseView::Values(data) => {
            let slice = data.get(from as usize..)?;
            let rel = if target.is_number() {
                find_number::<false>(slice, target, mode)
            } else {
                found_index(find_u64::<false>(slice, target.to_bits()))
            };
            (rel >= 0).then(|| from + rel as u32)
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
fn search_i32<const REV: bool>(data: &[i32], target: Value, bound: u32) -> DenseHit {
    let Some(needle) = target_as_i32(target) else {
        return DenseHit::NOT_FOUND;
    };
    let Some(slice) = bound_slice(data, bound, REV) else {
        return DenseHit::NOT_FOUND;
    };
    let base = if REV { 0 } else { bound };
    find_i32::<REV>(slice, needle).map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(base + rel as u32)
    })
}

#[inline(never)]
fn search_f64<const REV: bool>(
    data: &[f64],
    target: Value,
    bound: u32,
    mode: IndexEqMode,
) -> DenseHit {
    let Some(number) = target.as_f64() else {
        return DenseHit::NOT_FOUND;
    };
    if number.is_nan() && (REV || mode == IndexEqMode::StrictEq) {
        return DenseHit::NOT_FOUND;
    }
    let Some(slice) = bound_slice(data, bound, REV) else {
        return DenseHit::NOT_FOUND;
    };
    let base = if REV { 0 } else { bound };
    let found = if number.is_nan() {
        slice.iter().position(|value| value.is_nan())
    } else {
        find_f64::<REV>(slice, number)
    };
    found.map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(base + rel as u32)
    })
}

/// Searches a dense boxed `Value` array without shadow-stack sret frames.
/// Inlines target dispatch and returns `-1` sentinels from helpers in one register.
#[inline(never)]
fn search_values<const REV: bool>(
    vm: &mut Vm,
    elements: ElementsId,
    target: Value,
    bound: u32,
    mode: IndexEqMode,
    proto: Option<ObjectId>,
    single: bool,
) -> DenseHit {
    let proto_clear = single || crate::vm::inherits_no_index(vm, proto);
    let Some(DenseView::Values(data)) = vm.heap.elements.get_dense(elements) else {
        return DenseHit::NOT_FOUND;
    };
    let heap = &vm.heap;
    let Some(slice) = bound_slice(data, bound, REV) else {
        return DenseHit::NOT_FOUND;
    };
    let rel = if target.is_number() {
        find_number::<REV>(slice, target, mode)
    } else if let Some(id) = target.as_string() {
        find_string::<REV>(&heap.strings, slice, target, id)
    } else if let Some(id) = target.as_bigint() {
        find_bigint::<REV>(heap, slice, target, id)
    } else if !REV && mode == IndexEqMode::SameValueZero && proto_clear && target.is_undefined() {
        found_index(find_u64_pair_fwd(
            slice,
            Value::UNDEFINED.to_bits(),
            Value::EMPTY.to_bits(),
        ))
    } else {
        found_index(find_u64::<REV>(slice, target.to_bits()))
    };
    if !proto_clear {
        let rest = if rel >= 0 {
            let idx = rel as usize;
            let part = if REV {
                slice.get(idx + 1..)
            } else {
                slice.get(..idx)
            };
            part.unwrap_or(slice)
        } else {
            slice
        };
        if find_u64::<false>(rest, Value::EMPTY.to_bits()).is_some() {
            return DenseHit::BAIL;
        }
    }
    if rel < 0 {
        DenseHit::NOT_FOUND
    } else {
        DenseHit::found(if REV { rel as u32 } else { bound + rel as u32 })
    }
}

#[inline(never)]
fn find_number<const REV: bool>(slice: &[Value], target: Value, mode: IndexEqMode) -> i32 {
    found_index(match classify_number(target) {
        NumTarget::Zero => find_zero::<REV>(slice),
        NumTarget::Int(int) => {
            let a = Value::from_i32(int).to_bits();
            let b = f64::from(int).to_bits();
            if REV {
                find_u64_pair::<true>(slice, a, b)
            } else {
                find_u64_pair_fwd(slice, a, b)
            }
        }
        NumTarget::Float(float) => find_u64::<REV>(slice, float.to_bits()),
        NumTarget::NaN => {
            if REV || mode == IndexEqMode::StrictEq {
                return -1;
            }
            slice
                .iter()
                .position(|value| value.is_f64() && value.as_f64_unchecked().is_nan())
        }
    })
}

fn is_zero_value(value: Value) -> bool {
    let bits = value.to_bits();
    bits == Value::ZERO.to_bits() || (bits & 0x7FFF_FFFF_FFFF_FFFF) == 0
}

fn find_zero<const REV: bool>(slice: &[Value]) -> Option<usize> {
    if REV {
        slice.iter().rposition(|value| is_zero_value(*value))
    } else {
        slice.iter().position(|value| is_zero_value(*value))
    }
}

fn same_flat_text(left: Text<'_>, right: Text<'_>) -> bool {
    left.eq_text(right)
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
    let hash = data.stored_hash();
    if target_hash != 0 && hash != 0 && hash != target_hash {
        return false;
    }
    if let Some(Text::Latin1(left)) = target_text {
        if let Some(bytes) = data.ascii_bytes() {
            return left == bytes;
        }
        return match data {
            JsStringData::Latin1 { bytes, .. } => left == &**bytes,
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
fn find_string<const REV: bool>(
    strings: &StringArena,
    slice: &[Value],
    target: Value,
    target_id: StringId,
) -> i32 {
    let target_bits = target.to_bits();
    let target_len = strings.len(target_id);
    let target_hash = strings.get(target_id).map_or(0, |data| data.stored_hash());
    let target_text = strings.text(target_id);
    let slots = strings.dynamic.slots_slice();
    let matches = |value: Value| -> bool {
        if value.to_bits() == target_bits {
            return true;
        }
        let Some(other_id) = value.as_string() else {
            return false;
        };
        let raw = other_id.0.wrapping_sub(DYNAMIC_ID_OFFSET) as usize;
        if let Some(Some(data)) = slots.get(raw) {
            return data.len() == target_len
                && string_matches_data(
                    strings,
                    data,
                    other_id,
                    target_id,
                    target_hash,
                    target_text,
                );
        }
        target_len <= 1 && static_string_matches(strings, other_id, target_id, target_len)
    };
    if REV {
        found_index(slice.iter().rposition(|value| matches(*value)))
    } else {
        found_index(slice.iter().position(|value| matches(*value)))
    }
}

#[inline(never)]
fn find_bigint<const REV: bool>(
    heap: &Heap,
    slice: &[Value],
    target: Value,
    target_id: BigIntId,
) -> i32 {
    let target_bits = target.to_bits();
    let target_val = heap.bigint(target_id);
    let matches = |value: Value| {
        value.to_bits() == target_bits
            || value
                .as_bigint()
                .is_some_and(|other_id| heap.bigint(other_id) == target_val)
    };
    if REV {
        found_index(slice.iter().rposition(|value| matches(*value)))
    } else {
        found_index(slice.iter().position(|value| matches(*value)))
    }
}

/// Scans `slice` over `N`-wide chunks in `REV` order, then the tail.
#[inline(always)]
fn scan<const REV: bool, const N: usize, T>(
    slice: &[T],
    mask_of: impl Fn(&[T; N]) -> u32,
    matches: impl Fn(&T) -> bool,
) -> Option<usize> {
    let (chunks, tail) = slice.as_chunks::<N>();
    let base = chunks.len() * N;
    if REV {
        if let Some(offset) = tail.iter().rposition(&matches) {
            return Some(base + offset);
        }
        for (index, chunk) in chunks.iter().enumerate().rev() {
            let mask = mask_of(chunk);
            if mask != 0 {
                return Some(index * N + mask.ilog2() as usize);
            }
        }
        return None;
    }
    for (index, chunk) in chunks.iter().enumerate() {
        let mask = mask_of(chunk);
        if mask != 0 {
            return Some(index * N + mask.trailing_zeros() as usize);
        }
    }
    tail.iter().position(matches).map(|offset| base + offset)
}

/// Bitmask of the lanes a scalar predicate matches, mirroring the SIMD mask helpers.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn lane_mask<const N: usize, T>(chunk: &[T; N], pred: impl Fn(&T) -> bool) -> u32 {
    let mut mask = 0;
    for (lane, value) in chunk.iter().enumerate() {
        if pred(value) {
            mask |= 1 << lane;
        }
    }
    mask
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn u64_lane_mask4(chunk: &[Value; 4], target: u64) -> u32 {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle = u64x2(target, target);
    let first = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
    let second = u64x2(chunk[2].to_bits(), chunk[3].to_bits());
    let eq0 = i64x2_eq(first, needle);
    let eq1 = i64x2_eq(second, needle);
    if !v128_any_true(v128_or(eq0, eq1)) {
        return 0;
    }
    u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn u64_lane_mask4(chunk: &[Value; 4], target: u64) -> u32 {
    lane_mask(chunk, |value| value.to_bits() == target)
}

fn find_u64<const REV: bool>(slice: &[Value], target: u64) -> Option<usize> {
    scan::<REV, 4, Value>(
        slice,
        |chunk| u64_lane_mask4(chunk, target),
        |value| value.to_bits() == target,
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn u64_pair_mask2(chunk: &[Value; 2], a: u64, b: u64) -> u32 {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let value = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
    let eq = v128_or(i64x2_eq(value, u64x2(a, a)), i64x2_eq(value, u64x2(b, b)));
    if !v128_any_true(eq) {
        return 0;
    }
    u32::from(i64x2_bitmask(eq))
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn u64_pair_mask2(chunk: &[Value; 2], a: u64, b: u64) -> u32 {
    lane_mask(chunk, |value| {
        let bits = value.to_bits();
        bits == a || bits == b
    })
}

fn find_u64_pair<const REV: bool>(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    scan::<REV, 2, Value>(
        slice,
        |chunk| u64_pair_mask2(chunk, a, b),
        |value| {
            let bits = value.to_bits();
            bits == a || bits == b
        },
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    use core::arch::wasm32::{i64x2_bitmask, i64x2_eq, u64x2, v128_any_true, v128_or};
    let needle_a = u64x2(a, a);
    let needle_b = u64x2(b, b);
    let (chunks, tail) = slice.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        let v0 = u64x2(chunk[0].to_bits(), chunk[1].to_bits());
        let v1 = u64x2(chunk[2].to_bits(), chunk[3].to_bits());
        let eq0 = v128_or(i64x2_eq(v0, needle_a), i64x2_eq(v0, needle_b));
        let eq1 = v128_or(i64x2_eq(v1, needle_a), i64x2_eq(v1, needle_b));
        if v128_any_true(v128_or(eq0, eq1)) {
            let mask = u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2);
            return Some(index * 4 + mask.trailing_zeros() as usize);
        }
    }
    let base = chunks.len() * 4;
    tail.iter()
        .position(|value| {
            let bits = value.to_bits();
            bits == a || bits == b
        })
        .map(|offset| base + offset)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn find_u64_pair_fwd(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    slice.iter().position(|value| {
        let bits = value.to_bits();
        bits == a || bits == b
    })
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn i32_lane_mask4(chunk: &[i32; 4], needle: i32) -> u32 {
    use core::arch::wasm32::{i32x4, i32x4_bitmask, i32x4_eq, i32x4_splat};
    let value = i32x4(chunk[0], chunk[1], chunk[2], chunk[3]);
    u32::from(i32x4_bitmask(i32x4_eq(value, i32x4_splat(needle))))
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn i32_lane_mask4(chunk: &[i32; 4], needle: i32) -> u32 {
    lane_mask(chunk, |value| *value == needle)
}

#[inline(always)]
fn find_i32<const REV: bool>(slice: &[i32], needle: i32) -> Option<usize> {
    scan::<REV, 4, i32>(
        slice,
        |chunk| i32_lane_mask4(chunk, needle),
        |value| *value == needle,
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f64_lane_mask4(chunk: &[f64; 4], target: f64) -> u32 {
    use core::arch::wasm32::{f64x2, f64x2_eq, f64x2_splat, i64x2_bitmask, v128_any_true, v128_or};
    let needle = f64x2_splat(target);
    let eq0 = f64x2_eq(f64x2(chunk[0], chunk[1]), needle);
    let eq1 = f64x2_eq(f64x2(chunk[2], chunk[3]), needle);
    if !v128_any_true(v128_or(eq0, eq1)) {
        return 0;
    }
    u32::from(i64x2_bitmask(eq0)) | (u32::from(i64x2_bitmask(eq1)) << 2)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn f64_lane_mask4(chunk: &[f64; 4], target: f64) -> u32 {
    lane_mask(chunk, |value| *value == target)
}

fn find_f64<const REV: bool>(slice: &[f64], needle: f64) -> Option<usize> {
    scan::<REV, 4, f64>(
        slice,
        |chunk| f64_lane_mask4(chunk, needle),
        |value| *value == needle,
    )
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
