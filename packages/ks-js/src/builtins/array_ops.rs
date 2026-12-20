// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure dense-array operations and stable fallible sort kernels.

use core::cmp::Ordering;

use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, Heap};
use crate::string::{StringArena, StringKind};
use crate::value::{StringId, Value};

/// Comparison mode for [`index_of_dense`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IndexEqMode {
    /// `includes` semantics: `NaN` matches `NaN`, and `+0` matches `-0`.
    SameValueZero,
    /// `indexOf` semantics: strict equality, so `NaN` never matches.
    StrictEq,
}

/// Stable fallible sort: `undefined` sorts after defined values, holes last, errors propagate.
pub fn sort_values_with<F>(values: &mut [Value], mut compare: F) -> Result<(), JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    stable_sort_by(values, |left, right| {
        compare_sort_values(left, right, &mut compare)
    })
}

/// Default lexicographic sort; `Ok(false)` means an object needs the generic `ToString` path.
pub fn sort_default_lex(elements: &mut ElementsKind, heap: &mut Heap) -> Result<bool, JsError> {
    match elements {
        ElementsKind::Empty => Ok(true),
        ElementsKind::PackedI32(data) => {
            stable_sort_by(data, |left, right| Ok(compare_i32_lex(left, right)))?;
            Ok(true)
        }
        ElementsKind::PackedF64(data) => {
            let mut keys = Vec::with_capacity(data.len());
            let mut buffer = ryu_js::Buffer::new();
            for &value in data.iter() {
                keys.push(SortKey::Owned(buffer.format(value).to_owned()));
            }
            sort_with_keys(data, &keys, &heap.strings)?;
            Ok(true)
        }
        ElementsKind::PackedValues(data) => {
            let mut keys = Vec::with_capacity(data.len());
            for &value in data.iter() {
                let Some(key) = lex_key(value, heap)? else {
                    return Ok(false);
                };
                keys.push(key);
            }
            sort_with_keys(data, &keys, &heap.strings)?;
            Ok(true)
        }
        ElementsKind::Sparse(_) => Ok(false),
    }
}

/// Reverses dense elements in place, preserving holes and unboxed storage.
pub fn reverse_dense(elements: &mut ElementsKind) -> bool {
    match elements {
        ElementsKind::Empty => true,
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedI32(data) => reverse_slice(data),
        ElementsKind::PackedF64(data) => reverse_slice(data),
        ElementsKind::PackedValues(data) => reverse_slice(data),
    }
}

/// Fills `[start, end)`, keeping unboxed storage when the value fits.
pub fn fill_dense(elements: &mut ElementsKind, start: u32, end: u32, value: Value) -> bool {
    let len = elements.len();
    let begin = start.min(len) as usize;
    let finish = end.min(len) as usize;
    let finish = finish.max(begin);
    if begin >= finish {
        return !matches!(elements, ElementsKind::Sparse(_));
    }
    match elements {
        ElementsKind::Empty => true,
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedI32(data) => {
            if let Some(integer) = value.as_i32() {
                data[begin..finish].fill(integer);
            } else if value.is_number() {
                let number = value.as_f64().unwrap_or(f64::NAN);
                let mut widened: Vec<f64> = data.iter().map(|&item| f64::from(item)).collect();
                widened[begin..finish].fill(number);
                *elements = ElementsKind::PackedF64(widened);
            } else {
                let mut widened: Vec<Value> =
                    data.iter().map(|&item| Value::from_i32(item)).collect();
                widened[begin..finish].fill(value);
                *elements = ElementsKind::PackedValues(widened);
            }
            true
        }
        ElementsKind::PackedF64(data) => {
            if value.is_number() {
                let number = value.as_f64().unwrap_or(f64::NAN);
                data[begin..finish].fill(number);
            } else {
                let mut widened: Vec<Value> =
                    data.iter().map(|&item| Value::from_f64(item)).collect();
                widened[begin..finish].fill(value);
                *elements = ElementsKind::PackedValues(widened);
            }
            true
        }
        ElementsKind::PackedValues(data) => {
            data[begin..finish].fill(value);
            true
        }
    }
}

/// Copies `count` elements from `from` to `to` like `memmove`; false when out of range.
pub fn copy_within_dense(elements: &mut ElementsKind, from: u32, to: u32, count: u32) -> bool {
    let len = elements.len();
    if from.checked_add(count).is_none_or(|end| end > len)
        || to.checked_add(count).is_none_or(|end| end > len)
    {
        return false;
    }
    let source = from as usize;
    let target = to as usize;
    let length = count as usize;
    match elements {
        ElementsKind::Empty => true,
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedI32(data) => copy_slice(data, source, target, length),
        ElementsKind::PackedF64(data) => copy_slice(data, source, target, length),
        ElementsKind::PackedValues(data) => copy_slice(data, source, target, length),
    }
}

/// Slices `[start, end)`, preserving the storage kind; `None` for sparse storage.
pub fn slice_dense(elements: &ElementsKind, start: u32, end: u32) -> Option<ElementsKind> {
    let len = elements.len();
    let lo = start.min(len) as usize;
    let hi = end.min(len) as usize;
    let hi = hi.max(lo);
    match elements {
        ElementsKind::Empty => Some(ElementsKind::Empty),
        ElementsKind::Sparse(_) => None,
        ElementsKind::PackedI32(data) => Some(ElementsKind::PackedI32(slice_copy(data, lo, hi))),
        ElementsKind::PackedF64(data) => Some(ElementsKind::PackedF64(slice_copy(data, lo, hi))),
        ElementsKind::PackedValues(data) => {
            Some(ElementsKind::PackedValues(slice_copy(data, lo, hi)))
        }
    }
}

/// Finds the first matching element at or after `from`, ignoring holes.
pub fn index_of_dense(
    elements: &ElementsKind,
    target: Value,
    from: u32,
    mode: IndexEqMode,
) -> Option<u32> {
    let start = from as usize;
    match elements {
        ElementsKind::Empty => None,
        ElementsKind::PackedI32(data) => {
            let number = target.as_f64()?;
            if number.is_nan() {
                return None;
            }
            data.iter()
                .enumerate()
                .skip(start)
                .find(|(_, item)| f64::from(**item) == number)
                .map(|(index, _)| index as u32)
        }
        ElementsKind::PackedF64(data) => {
            let number = target.as_f64()?;
            if mode == IndexEqMode::StrictEq && number.is_nan() {
                return None;
            }
            data.iter()
                .enumerate()
                .skip(start)
                .find(|(_, item)| {
                    if number.is_nan() {
                        item.is_nan()
                    } else {
                        **item == number
                    }
                })
                .map(|(index, _)| index as u32)
        }
        ElementsKind::PackedValues(data) => data
            .iter()
            .enumerate()
            .skip(start)
            .find(|(_, item)| !item.is_empty() && values_equal(**item, target, mode))
            .map(|(index, _)| index as u32),
        ElementsKind::Sparse(_) => None,
    }
}

/// Appends dense values, preserving or widening storage; returns the new length.
pub fn push_dense(elements: &mut ElementsKind, values: &[Value]) -> Option<u32> {
    let new_len = u32::try_from(elements.len() as usize + values.len()).ok()?;
    let len = elements.len();
    splice_dense(elements, len, 0, values).map(|_| new_len)
}

/// Pops the last dense element, mapping a trailing hole to `undefined`.
pub fn pop_dense(elements: &mut ElementsKind) -> Option<Value> {
    match elements {
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
        ElementsKind::PackedI32(data) => data.pop().map(Value::from_i32),
        ElementsKind::PackedF64(data) => data.pop().map(Value::from_f64),
        ElementsKind::PackedValues(data) => data.pop().map(hole_to_undefined),
    }
}

/// Removes and returns the first dense element, mapping a leading hole to `undefined`.
pub fn shift_dense(elements: &mut ElementsKind) -> Option<Value> {
    match elements {
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
        ElementsKind::PackedI32(data) => take_first(data).map(Value::from_i32),
        ElementsKind::PackedF64(data) => take_first(data).map(Value::from_f64),
        ElementsKind::PackedValues(data) => take_first(data).map(hole_to_undefined),
    }
}

/// Prepends dense values, preserving or widening storage; returns the new length.
pub fn unshift_dense(elements: &mut ElementsKind, values: &[Value]) -> Option<u32> {
    let new_len = u32::try_from(elements.len() as usize + values.len()).ok()?;
    splice_dense(elements, 0, 0, values).map(|_| new_len)
}

/// Replaces `[start, start + delete_count)` with `items`, returning deleted elements.
pub fn splice_dense(
    elements: &mut ElementsKind,
    start: u32,
    delete_count: u32,
    items: &[Value],
) -> Option<ElementsKind> {
    let len = elements.len();
    let begin = start.min(len);
    let end = begin.saturating_add(delete_count).min(len);
    let begin = begin as usize;
    let end = end as usize;
    match elements {
        ElementsKind::Sparse(_) => None,
        ElementsKind::Empty => {
            if !items.is_empty() {
                *elements = kind_from_values(items);
            }
            Some(ElementsKind::Empty)
        }
        ElementsKind::PackedI32(data) => {
            let deleted = ElementsKind::PackedI32(data[begin..end].to_vec());
            if items.iter().all(|value| value.is_i32()) {
                let mut added = items.iter().map(|value| value.as_i32_unchecked());
                drop(data.splice(begin..end, &mut added));
            } else if items.iter().all(|value| value.is_number()) {
                let mut widened: Vec<f64> = data.iter().map(|&item| f64::from(item)).collect();
                let added = items.iter().map(|value| number_to_f64(*value));
                drop(widened.splice(begin..end, added));
                *elements = ElementsKind::PackedF64(widened);
            } else {
                let mut widened: Vec<Value> =
                    data.iter().map(|&item| Value::from_i32(item)).collect();
                drop(widened.splice(begin..end, items.iter().copied()));
                *elements = ElementsKind::PackedValues(widened);
            }
            Some(deleted)
        }
        ElementsKind::PackedF64(data) => {
            let deleted = ElementsKind::PackedF64(data[begin..end].to_vec());
            if items.iter().all(|value| value.is_number()) {
                let added = items.iter().map(|value| number_to_f64(*value));
                drop(data.splice(begin..end, added));
            } else {
                let mut widened: Vec<Value> =
                    data.iter().map(|&item| Value::from_f64(item)).collect();
                drop(widened.splice(begin..end, items.iter().copied()));
                *elements = ElementsKind::PackedValues(widened);
            }
            Some(deleted)
        }
        ElementsKind::PackedValues(data) => {
            let deleted = ElementsKind::PackedValues(data[begin..end].to_vec());
            drop(data.splice(begin..end, items.iter().copied()));
            Some(deleted)
        }
    }
}

fn reverse_slice<T>(data: &mut [T]) -> bool {
    data.reverse();
    true
}

fn copy_slice<T: Copy>(data: &mut [T], source: usize, target: usize, length: usize) -> bool {
    data.copy_within(source..source + length, target);
    true
}

fn slice_copy<T: Clone>(data: &[T], lo: usize, hi: usize) -> Vec<T> {
    data[lo..hi].to_vec()
}

fn take_first<T: Copy>(data: &mut Vec<T>) -> Option<T> {
    if data.is_empty() {
        None
    } else {
        Some(data.remove(0))
    }
}

fn compare_sort_values<F>(left: Value, right: Value, compare: &mut F) -> Result<Ordering, JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    let left_rank = value_sort_rank(left);
    let right_rank = value_sort_rank(right);
    if left_rank != right_rank {
        return Ok(left_rank.cmp(&right_rank));
    }
    if left_rank != 0 {
        return Ok(Ordering::Equal);
    }
    compare(left, right)
}

fn value_sort_rank(value: Value) -> u8 {
    if value.is_empty() {
        2
    } else if value.is_undefined() {
        1
    } else {
        0
    }
}

const INSERTION_SORT_THRESHOLD: usize = 24;

fn stable_sort_by<T: Copy, F>(items: &mut [T], mut compare: F) -> Result<(), JsError>
where
    F: FnMut(T, T) -> Result<Ordering, JsError>,
{
    let len = items.len();
    if len < 2 {
        return Ok(());
    }
    let mut chunk_start = 0;
    while chunk_start < len {
        let chunk_end = (chunk_start + INSERTION_SORT_THRESHOLD).min(len);
        insertion_sort(&mut items[chunk_start..chunk_end], &mut compare)?;
        chunk_start = chunk_end;
    }
    let mut scratch = items.to_vec();
    let mut width = INSERTION_SORT_THRESHOLD;
    let mut result_in_scratch = false;
    while width < len {
        if result_in_scratch {
            merge_pass(&scratch, items, width, &mut compare)?;
        } else {
            merge_pass(items, &mut scratch, width, &mut compare)?;
        }
        result_in_scratch = !result_in_scratch;
        width = width.saturating_mul(2);
    }
    if result_in_scratch {
        items.copy_from_slice(&scratch);
    }
    Ok(())
}

fn insertion_sort<T: Copy, F>(items: &mut [T], compare: &mut F) -> Result<(), JsError>
where
    F: FnMut(T, T) -> Result<Ordering, JsError>,
{
    let mut index = 1;
    while index < items.len() {
        let item = items[index];
        let mut position = index;
        while position > 0 && compare(items[position - 1], item)? == Ordering::Greater {
            items[position] = items[position - 1];
            position -= 1;
        }
        items[position] = item;
        index += 1;
    }
    Ok(())
}

fn merge_pass<T: Copy, F>(
    source: &[T],
    destination: &mut [T],
    width: usize,
    compare: &mut F,
) -> Result<(), JsError>
where
    F: FnMut(T, T) -> Result<Ordering, JsError>,
{
    let len = source.len();
    let mut start = 0;
    while start < len {
        let middle = (start + width).min(len);
        let end = (start + width.saturating_mul(2)).min(len);
        let mut left = start;
        let mut right = middle;
        let mut output = start;
        while left < middle && right < end {
            if compare(source[left], source[right])? == Ordering::Greater {
                destination[output] = source[right];
                right += 1;
            } else {
                destination[output] = source[left];
                left += 1;
            }
            output += 1;
        }
        while left < middle {
            destination[output] = source[left];
            left += 1;
            output += 1;
        }
        while right < end {
            destination[output] = source[right];
            right += 1;
            output += 1;
        }
        start = end;
    }
    Ok(())
}

enum SortKey {
    Str(StringId),
    Owned(String),
    Undefined,
    Hole,
}

impl SortKey {
    fn rank(&self) -> u8 {
        match self {
            Self::Str(_) | Self::Owned(_) => 0,
            Self::Undefined => 1,
            Self::Hole => 2,
        }
    }
}

fn sort_with_keys<T: Copy>(
    values: &mut [T],
    keys: &[SortKey],
    strings: &StringArena,
) -> Result<(), JsError> {
    let mut order: Vec<usize> = (0..keys.len()).collect();
    stable_sort_by(&mut order, |left, right| {
        Ok(compare_lex_keys(&keys[left], &keys[right], strings))
    })?;
    let sorted: Vec<T> = order.iter().map(|&index| values[index]).collect();
    values.copy_from_slice(&sorted);
    Ok(())
}

fn compare_lex_keys(left: &SortKey, right: &SortKey, strings: &StringArena) -> Ordering {
    let left_rank = left.rank();
    let right_rank = right.rank();
    if left_rank != right_rank {
        return left_rank.cmp(&right_rank);
    }
    match (left, right) {
        (SortKey::Str(a), SortKey::Str(b)) => {
            compare_views(string_view(strings, *a), string_view(strings, *b))
        }
        (SortKey::Str(a), SortKey::Owned(b)) => {
            compare_views(string_view(strings, *a), StrView::Latin1(b.as_bytes()))
        }
        (SortKey::Owned(a), SortKey::Str(b)) => {
            compare_views(StrView::Latin1(a.as_bytes()), string_view(strings, *b))
        }
        (SortKey::Owned(a), SortKey::Owned(b)) => a.as_bytes().cmp(b.as_bytes()),
        _ => Ordering::Equal,
    }
}

fn lex_key(value: Value, heap: &mut Heap) -> Result<Option<SortKey>, JsError> {
    if value.is_empty() {
        return Ok(Some(SortKey::Hole));
    }
    if value.is_undefined() {
        return Ok(Some(SortKey::Undefined));
    }
    if let Some(id) = value.as_string() {
        heap.strings.flatten(id);
        return Ok(Some(SortKey::Str(id)));
    }
    if let Some(integer) = value.as_i32() {
        return Ok(Some(SortKey::Owned(integer.to_string())));
    }
    if value.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        let text = buffer.format(value.as_f64_unchecked()).to_owned();
        return Ok(Some(SortKey::Owned(text)));
    }
    if let Some(flag) = value.as_bool() {
        let text = if flag { "true" } else { "false" }.to_owned();
        return Ok(Some(SortKey::Owned(text)));
    }
    if value.is_null() {
        return Ok(Some(SortKey::Owned("null".to_owned())));
    }
    if let Some(id) = value.as_bigint() {
        let Some(big) = heap.bigint(id) else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "bigint handle is not live",
            ));
        };
        return Ok(Some(SortKey::Owned(big.to_string())));
    }
    if value.is_symbol() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Cannot convert a Symbol value to a string",
        ));
    }
    Ok(None)
}

enum StrView<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

const fn build_static_latin1() -> [u8; 128] {
    let mut bytes = [0u8; 128];
    let mut index = 0;
    while index < 128 {
        bytes[index] = index as u8;
        index += 1;
    }
    bytes
}

const STATIC_LATIN1: [u8; 128] = build_static_latin1();

fn string_view(strings: &StringArena, id: StringId) -> StrView<'_> {
    if !id.is_gc_managed() {
        if id.0 == 0 || id.0 > 128 {
            return StrView::Latin1(&[]);
        }
        let index = (id.0 - 1) as usize;
        return StrView::Latin1(&STATIC_LATIN1[index..=index]);
    }
    match strings.get(id).map(|data| &data.kind) {
        Some(StringKind::Latin1(bytes)) => StrView::Latin1(bytes),
        Some(StringKind::Utf16(units)) => StrView::Utf16(units),
        _ => StrView::Latin1(&[]),
    }
}

fn compare_views(left: StrView<'_>, right: StrView<'_>) -> Ordering {
    match (left, right) {
        (StrView::Latin1(a), StrView::Latin1(b)) => a.cmp(b),
        (StrView::Utf16(a), StrView::Utf16(b)) => a.cmp(b),
        (StrView::Latin1(a), StrView::Utf16(b)) => compare_latin1_utf16(a, b),
        (StrView::Utf16(a), StrView::Latin1(b)) => compare_latin1_utf16(b, a).reverse(),
    }
}

fn compare_latin1_utf16(latin1: &[u8], utf16: &[u16]) -> Ordering {
    let left_units = latin1.iter().map(|&byte| u16::from(byte));
    let right_units = utf16.iter().copied();
    for (left, right) in left_units.zip(right_units) {
        if left != right {
            return left.cmp(&right);
        }
    }
    latin1.len().cmp(&utf16.len())
}

fn compare_i32_lex(left: i32, right: i32) -> Ordering {
    if (left < 0) != (right < 0) {
        return if left < 0 {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let mut left_buf = [0u8; 12];
    let mut right_buf = [0u8; 12];
    decimal_magnitude(left.unsigned_abs(), &mut left_buf)
        .cmp(decimal_magnitude(right.unsigned_abs(), &mut right_buf))
}

fn decimal_magnitude(mut value: u32, buffer: &mut [u8; 12]) -> &[u8] {
    let mut index = buffer.len();
    loop {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    &buffer[index..]
}

fn values_equal(left: Value, right: Value, mode: IndexEqMode) -> bool {
    if mode == IndexEqMode::SameValueZero {
        return Value::same_value_zero(left, right);
    }
    if Value::both_number(left, right) {
        let a = left.as_f64().unwrap_or(f64::NAN);
        let b = right.as_f64().unwrap_or(f64::NAN);
        return !a.is_nan() && !b.is_nan() && a == b;
    }
    left == right
}

fn hole_to_undefined(value: Value) -> Value {
    if value.is_empty() {
        Value::UNDEFINED
    } else {
        value
    }
}

fn number_to_f64(value: Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

fn kind_from_values(values: &[Value]) -> ElementsKind {
    if values.is_empty() {
        return ElementsKind::Empty;
    }
    if values.iter().all(|value| value.is_i32()) {
        let data = values
            .iter()
            .map(|value| value.as_i32_unchecked())
            .collect();
        return ElementsKind::PackedI32(data);
    }
    if values.iter().all(|value| value.is_number()) {
        let data = values.iter().map(|value| number_to_f64(*value)).collect();
        return ElementsKind::PackedF64(data);
    }
    ElementsKind::PackedValues(values.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{ObjectId, SymbolId};
    use num_bigint::BigInt;

    fn ints(values: &[i32]) -> ElementsKind {
        ElementsKind::PackedI32(values.to_vec())
    }

    fn floats(values: &[f64]) -> ElementsKind {
        ElementsKind::PackedF64(values.to_vec())
    }

    fn packed(values: &[Value]) -> ElementsKind {
        ElementsKind::PackedValues(values.to_vec())
    }

    fn sparse() -> ElementsKind {
        ElementsKind::Sparse(Default::default())
    }

    fn i32_values(values: &[i32]) -> Vec<Value> {
        values.iter().map(|&value| Value::from_i32(value)).collect()
    }

    fn string(heap: &mut Heap, text: &str) -> Value {
        Value::from_string(heap.strings.intern_str(text))
    }

    fn find(elements: &ElementsKind, target: Value, from: u32, strict: bool) -> Option<u32> {
        let mode = if strict {
            IndexEqMode::StrictEq
        } else {
            IndexEqMode::SameValueZero
        };
        index_of_dense(elements, target, from, mode)
    }

    fn assert_i32(elements: &ElementsKind, expected: &[i32]) {
        match elements {
            ElementsKind::PackedI32(data) => assert_eq!(data, expected),
            other => panic!("expected PackedI32, got {other:?}"),
        }
    }

    fn assert_f64(elements: &ElementsKind, expected: &[f64]) {
        match elements {
            ElementsKind::PackedF64(data) => assert_eq!(data, expected),
            other => panic!("expected PackedF64, got {other:?}"),
        }
    }

    fn assert_values(elements: &ElementsKind, expected: &[Value]) {
        match elements {
            ElementsKind::PackedValues(data) => assert_eq!(data, expected),
            other => panic!("expected PackedValues, got {other:?}"),
        }
    }

    fn f64_data(elements: &ElementsKind) -> &[f64] {
        match elements {
            ElementsKind::PackedF64(data) => data,
            other => panic!("expected PackedF64, got {other:?}"),
        }
    }

    #[test]
    fn sort_values_with_is_stable_across_merge_passes() {
        let mut input: Vec<Value> = (1..=60u32)
            .map(|raw| Value::from_object(ObjectId::from_raw(raw).unwrap()))
            .collect();
        sort_values_with(&mut input, |left, right| {
            let a = left.as_object().unwrap().raw() % 5;
            let b = right.as_object().unwrap().raw() % 5;
            Ok::<Ordering, JsError>(a.cmp(&b))
        })
        .unwrap();
        let mut last_key = 0;
        let mut last_raw = [0u32; 5];
        for value in input {
            let raw = value.as_object().unwrap().raw();
            let key = (raw % 5) as usize;
            assert!(key >= last_key && raw > last_raw[key]);
            last_raw[key] = raw;
            last_key = key;
        }
    }

    #[test]
    fn sort_values_with_ranks_undefined_before_holes_and_skips_them() {
        let mut input = vec![Value::UNDEFINED, Value::from_i32(3), Value::EMPTY];
        input.extend(i32_values(&[1]));
        input.push(Value::UNDEFINED);
        input.push(Value::from_i32(2));
        let mut calls = 0;
        sort_values_with(&mut input, |left, right| {
            calls += 1;
            assert!(!left.is_empty() && !right.is_empty());
            assert!(!left.is_undefined() && !right.is_undefined());
            let a = left.as_i32().unwrap();
            let b = right.as_i32().unwrap();
            Ok::<Ordering, JsError>(a.cmp(&b))
        })
        .unwrap();
        assert!(calls > 0);
        let mut expected = i32_values(&[1, 2, 3]);
        expected.extend([Value::UNDEFINED, Value::UNDEFINED, Value::EMPTY]);
        assert_eq!(input, expected);
    }

    #[test]
    fn sort_values_with_propagates_errors_and_tolerates_inconsistent_comparators() {
        let mut input = i32_values(&[2, 1, 3]);
        let error = sort_values_with(&mut input, |_, _| {
            Err(JsError::new(ErrorKind::RangeError, "boom"))
        })
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message, "boom");
        let mut input = i32_values(&[1, 2, 3, 4, 5]);
        sort_values_with(&mut input, |left, right| {
            let a = left.as_i32().unwrap() % 3;
            let b = right.as_i32().unwrap() % 3;
            Ok::<Ordering, JsError>(a.cmp(&b))
        })
        .unwrap();
        input.sort_by_key(|value| value.as_i32().unwrap());
        assert_eq!(input, i32_values(&[1, 2, 3, 4, 5]));
    }

    #[test]
    fn sort_default_lex_numbers_match_number_to_string() {
        let mut heap = Heap::new();
        let mut int_data = ints(&[10, 2, -1, 0, 100, -20, i32::MIN, i32::MAX]);
        assert!(sort_default_lex(&mut int_data, &mut heap).unwrap());
        assert_i32(&int_data, &[-1, -20, i32::MIN, 0, 10, 100, 2, i32::MAX]);
        let values = [
            10.0,
            2.0,
            -0.0,
            1.5,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
        ];
        let mut float_data = floats(&values);
        assert!(sort_default_lex(&mut float_data, &mut heap).unwrap());
        let data = f64_data(&float_data);
        assert_eq!(data[0], f64::NEG_INFINITY);
        assert!(data[1] == 0.0 && data[1].is_sign_negative());
        assert!(data[2] == 0.0 && data[2].is_sign_positive());
        assert_eq!(&data[3..7], &[1.5, 10.0, 2.0, f64::INFINITY]);
        assert!(data[7].is_nan());
    }

    #[test]
    fn sort_default_lex_packed_values_compares_primitives_and_specials() {
        let mut heap = Heap::new();
        let two = string(&mut heap, "2");
        let acute = string(&mut heap, "é");
        let wide = string(&mut heap, "\u{100}");
        let big = Value::from_bigint(heap.alloc_bigint(BigInt::from(12)));
        let mut input = vec![Value::from_i32(10), two, Value::from_i32(2)];
        input.extend([Value::TRUE, Value::NULL, Value::UNDEFINED]);
        input.extend([Value::EMPTY, acute, wide, big]);
        let mut elements = packed(&input);
        assert!(sort_default_lex(&mut elements, &mut heap).unwrap());
        let mut expected = vec![Value::from_i32(10), big, two, Value::from_i32(2)];
        expected.extend([Value::NULL, Value::TRUE, acute, wide]);
        expected.extend([Value::UNDEFINED, Value::EMPTY]);
        assert_values(&elements, &expected);
    }

    #[test]
    fn sort_default_lex_compares_utf16_units_and_flattens_ropes() {
        let mut heap = Heap::new();
        let a = string(&mut heap, "a");
        let ab = string(&mut heap, "ab");
        let wide = string(&mut heap, "a\u{100}");
        let left = heap.strings.intern_latin1(b"a");
        let right = heap.strings.intern_latin1(b"b");
        let rope = Value::from_string(heap.strings.rope(left, right));
        let z = string(&mut heap, "z");
        let mut elements = packed(&[z, wide, rope, ab, a]);
        assert!(sort_default_lex(&mut elements, &mut heap).unwrap());
        assert_values(&elements, &[a, rope, ab, wide, z]);
    }

    #[test]
    fn sort_default_lex_falls_back_on_objects_and_errors_on_symbols() {
        let mut heap = Heap::new();
        let object = Value::from_object(ObjectId::from_raw(1).unwrap());
        let mut elements = packed(&[Value::from_i32(2), object, Value::from_i32(1)]);
        assert!(!sort_default_lex(&mut elements, &mut heap).unwrap());
        assert_values(&elements, &[Value::from_i32(2), object, Value::from_i32(1)]);
        let symbol = Value::from_symbol(SymbolId(40));
        let mut with_symbol = packed(&[symbol, Value::from_i32(1)]);
        let error = sort_default_lex(&mut with_symbol, &mut heap).unwrap_err();
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert!(!sort_default_lex(&mut sparse(), &mut heap).unwrap());
        assert!(sort_default_lex(&mut ElementsKind::Empty, &mut heap).unwrap());
    }

    #[test]
    fn reverse_and_fill_dense_preserve_or_promote_kinds() {
        let mut values = ints(&[1, 2, 3]);
        assert!(reverse_dense(&mut values));
        assert_i32(&values, &[3, 2, 1]);
        let mut values = floats(&[1.5, -0.0, 2.5]);
        assert!(reverse_dense(&mut values));
        assert_f64(&values, &[2.5, -0.0, 1.5]);
        assert!(f64_data(&values)[1].is_sign_negative());
        let mut values = packed(&[Value::TRUE, Value::EMPTY, Value::NULL]);
        assert!(reverse_dense(&mut values));
        assert_values(&values, &[Value::NULL, Value::EMPTY, Value::TRUE]);
        assert!(reverse_dense(&mut ElementsKind::Empty));
        assert!(!reverse_dense(&mut sparse()));
        let mut values = ints(&[1, 2, 3, 4]);
        assert!(fill_dense(&mut values, 1, 3, Value::from_i32(9)));
        assert_i32(&values, &[1, 9, 9, 4]);
        assert!(fill_dense(&mut values, 4, 2, Value::from_i32(0)));
        assert_i32(&values, &[1, 9, 9, 4]);
        assert!(fill_dense(&mut values, 0, 9, Value::from_f64(1.5)));
        assert_f64(&values, &[1.5, 1.5, 1.5, 1.5]);
        let mut floats = floats(&[0.0, 0.0]);
        assert!(fill_dense(&mut floats, 0, 2, Value::from_i32(7)));
        assert_f64(&floats, &[7.0, 7.0]);
        assert!(fill_dense(&mut values, 0, 1, Value::TRUE));
        assert!(matches!(values, ElementsKind::PackedValues(_)));
        assert!(!fill_dense(&mut sparse(), 0, 1, Value::NULL));
    }

    #[test]
    fn copy_within_and_slice_dense_preserve_kinds_and_bounds() {
        let mut values = ints(&[1, 2, 3, 4, 5]);
        assert!(copy_within_dense(&mut values, 0, 2, 3));
        assert_i32(&values, &[1, 2, 1, 2, 3]);
        assert!(copy_within_dense(&mut values, 2, 0, 3));
        assert_i32(&values, &[1, 2, 3, 2, 3]);
        assert!(!copy_within_dense(&mut values, 3, 0, 3));
        assert!(copy_within_dense(&mut values, 1, 2, 0));
        let sliced = slice_dense(&values, 1, 4).unwrap();
        assert_i32(&sliced, &[2, 3, 2]);
        assert!(slice_dense(&values, 4, 2).map(|s| s.is_empty()).unwrap());
        let mut floats = floats(&[1.0, 2.0, 3.0]);
        assert!(copy_within_dense(&mut floats, 2, 0, 1));
        assert_f64(&floats, &[3.0, 2.0, 3.0]);
        assert_f64(&slice_dense(&floats, 0, 2).unwrap(), &[3.0, 2.0]);
        let mut values = packed(&[Value::from_i32(1), Value::from_i32(2)]);
        assert!(copy_within_dense(&mut values, 0, 1, 1));
        assert_values(&values, &[Value::from_i32(1), Value::from_i32(1)]);
        assert!(slice_dense(&sparse(), 0, 1).is_none());
    }

    #[test]
    fn index_of_dense_handles_holes_nan_and_equality_modes() {
        let values = ints(&[1, 2, 3, 2]);
        let nan = Value::from_f64(f64::NAN);
        assert_eq!(find(&values, Value::from_f64(2.0), 2, true), Some(3));
        assert_eq!(find(&values, nan, 0, false), None);
        assert_eq!(find(&values, Value::TRUE, 0, true), None);
        let floats = floats(&[1.0, f64::NAN, -0.0, 2.0]);
        assert_eq!(find(&floats, nan, 0, false), Some(1));
        assert_eq!(find(&floats, nan, 0, true), None);
        assert_eq!(find(&floats, Value::from_i32(0), 0, true), Some(2));
        let vals = packed(&[Value::EMPTY, nan, Value::TRUE, Value::from_f64(1.0)]);
        assert_eq!(find(&vals, nan, 0, false), Some(1));
        assert_eq!(find(&vals, Value::from_i32(1), 0, true), Some(3));
        assert_eq!(find(&vals, Value::EMPTY, 0, false), None);
    }

    #[test]
    fn push_pop_and_shift_dense_preserve_kinds_and_map_holes() {
        let mut values = ElementsKind::Empty;
        assert_eq!(push_dense(&mut values, &i32_values(&[1, 2])), Some(2));
        assert_i32(&values, &[1, 2]);
        assert_eq!(push_dense(&mut values, &[Value::from_f64(2.5)]), Some(3));
        assert_f64(&values, &[1.0, 2.0, 2.5]);
        assert_eq!(push_dense(&mut values, &i32_values(&[3])), Some(4));
        assert!(matches!(values, ElementsKind::PackedF64(_)));
        assert_eq!(push_dense(&mut values, &[Value::TRUE]), Some(5));
        assert!(matches!(values, ElementsKind::PackedValues(_)));
        assert_eq!(pop_dense(&mut values), Some(Value::TRUE));
        let mut holes = packed(&[Value::from_i32(1), Value::EMPTY]);
        assert_eq!(pop_dense(&mut holes), Some(Value::UNDEFINED));
        assert_eq!(pop_dense(&mut holes), Some(Value::from_i32(1)));
        assert_eq!(pop_dense(&mut holes), None);
        let mut floats = floats(&[1.5, 2.5]);
        assert_eq!(shift_dense(&mut floats), Some(Value::from_f64(1.5)));
        assert_f64(&floats, &[2.5]);
        let mut leading = packed(&[Value::EMPTY, Value::FALSE]);
        assert_eq!(shift_dense(&mut leading), Some(Value::UNDEFINED));
        assert_values(&leading, &[Value::FALSE]);
        assert_eq!(shift_dense(&mut ElementsKind::Empty), None);
        let mut map = sparse();
        assert!(push_dense(&mut map, &[Value::NULL]).is_none());
        assert!(pop_dense(&mut map).is_none());
    }

    #[test]
    fn unshift_and_splice_dense_preserve_or_widen_storage() {
        let mut values = ints(&[2, 3]);
        assert_eq!(unshift_dense(&mut values, &i32_values(&[1])), Some(3));
        assert_i32(&values, &[1, 2, 3]);
        assert_eq!(unshift_dense(&mut values, &[Value::from_f64(0.5)]), Some(4));
        assert_f64(&values, &[0.5, 1.0, 2.0, 3.0]);
        let mut floats = floats(&[1.0]);
        assert_eq!(unshift_dense(&mut floats, &[Value::NULL]), Some(2));
        assert_values(&floats, &[Value::NULL, Value::from_f64(1.0)]);
        let mut values = ints(&[1, 2, 3, 4]);
        let deleted = splice_dense(&mut values, 1, 2, &i32_values(&[9])).unwrap();
        assert_i32(&deleted, &[2, 3]);
        assert_i32(&values, &[1, 9, 4]);
        let deleted = splice_dense(&mut values, 0, 0, &i32_values(&[0, 1])).unwrap();
        assert_i32(&deleted, &[]);
        assert_i32(&values, &[0, 1, 1, 9, 4]);
        let deleted = splice_dense(&mut values, 2, 1, &[Value::from_f64(2.5)]).unwrap();
        assert_i32(&deleted, &[1]);
        assert_f64(&values, &[0.0, 1.0, 2.5, 9.0, 4.0]);
        let deleted = splice_dense(&mut values, 4, 5, &[Value::TRUE]).unwrap();
        assert_f64(&deleted, &[4.0]);
        let mut expected = vec![Value::from_f64(0.0), Value::from_f64(1.0)];
        expected.extend([Value::from_f64(2.5), Value::from_f64(9.0), Value::TRUE]);
        assert_values(&values, &expected);
        let mut values = packed(&[Value::from_i32(1), Value::EMPTY, Value::from_i32(3)]);
        let deleted = splice_dense(&mut values, 0, 2, &[Value::NULL]).unwrap();
        assert_values(&deleted, &[Value::from_i32(1), Value::EMPTY]);
        assert_values(&values, &[Value::NULL, Value::from_i32(3)]);
        let mut empty = ElementsKind::Empty;
        let deleted = splice_dense(&mut empty, 0, 0, &i32_values(&[5])).unwrap();
        assert!(matches!(deleted, ElementsKind::Empty));
        assert_i32(&empty, &[5]);
        assert!(splice_dense(&mut sparse(), 0, 0, &[]).is_none());
    }
}
