// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure dense-array operations and stable fallible sort kernels.

use core::cmp::Ordering;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::JsError;
use crate::heap::ElementsKind;
use crate::string::{JsStringData, StringArena};
use crate::value::{StringId, Value};
use crate::vm::Vm;

mod lex_sort;
mod search;
#[cfg(test)]
mod search_tests;
pub(crate) use lex_sort::{SortKey, lex_key, sort_with_keys};
pub(crate) use lex_sort::sort_indices_stable;
pub(crate) use search::{
    DenseHit, search_dense_fwd, search_dense_rev, search_shortcut_fwd, search_shortcut_rev,
};

/// Comparison mode for [`index_of_dense`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IndexEqMode {
    /// `includes` semantics: `NaN` matches `NaN`, and `+0` matches `-0`.
    SameValueZero,
    /// `indexOf` semantics: strict equality, so `NaN` never matches.
    StrictEq,
}

/// Default lexicographic sort; `Ok(false)` means that an object or symbol needs the generic path.
pub fn sort_default_lex(elements: &mut ElementsKind, vm: &mut Vm) -> Result<bool, JsError> {
    match elements {
        ElementsKind::Empty => Ok(true),
        ElementsKind::PackedI32(data) => {
            sort_i32_lex(data);
            Ok(true)
        }
        ElementsKind::PackedF64(data) => {
            let mut keys = Vec::with_capacity(data.len());
            let mut buffer = ryu_js::Buffer::new();
            for &value in data.iter() {
                keys.push(SortKey::text(buffer.format(value)));
            }
            sort_with_keys(data, &keys, vm)?;
            Ok(true)
        }
        ElementsKind::PackedValues(data) => {
            if lex_sort::try_sort_short_strings(data, &vm.heap.strings) {
                return Ok(true);
            }
            let mut keys = Vec::with_capacity(data.len());
            for &value in data.iter() {
                let Some(key) = lex_key(value, vm)? else {
                    return Ok(false);
                };
                keys.push(key);
            }
            sort_with_keys(data, &keys, vm)?;
            Ok(true)
        }
        ElementsKind::InlineValue(_) => Ok(true),
        ElementsKind::InlineI32 { .. } => {
            elements.materialize_vec();
            sort_default_lex(elements, vm)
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
        ElementsKind::InlineValue(_) => true,
        ElementsKind::InlineI32 { len, data } => {
            reverse_slice(&mut data[..usize::from(*len).min(3)])
        }
    }
}

pub(crate) const PACK_FILL_MIN_LEN: usize = 128;

/// Fills `[start, end)`, keeping unboxed storage when the value fits.
pub fn fill_dense(elements: &mut ElementsKind, start: u32, end: u32, value: Value) -> bool {
    let len = elements.len();
    let begin = start.min(len) as usize;
    let finish = end.min(len) as usize;
    let finish = finish.max(begin);
    if begin >= finish {
        return !matches!(elements, ElementsKind::Sparse(_));
    }
    elements.materialize_vec();
    match elements {
        ElementsKind::Empty => true,
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedI32(data) => {
            if let Some(integer) = value.as_i32() {
                data[begin..finish].fill(integer);
            } else if value.is_number() {
                let mut widened = i32_to_f64(data);
                widened[begin..finish].fill(number_to_f64(value));
                *elements = ElementsKind::PackedF64(widened);
            } else {
                let mut widened = i32_to_values(data);
                widened[begin..finish].fill(value);
                *elements = ElementsKind::PackedValues(widened);
            }
            true
        }
        ElementsKind::PackedF64(data) => {
            if value.is_number() {
                data[begin..finish].fill(number_to_f64(value));
            } else {
                let mut widened = f64_to_values(data);
                widened[begin..finish].fill(value);
                *elements = ElementsKind::PackedValues(widened);
            }
            true
        }
        ElementsKind::PackedValues(data) => {
            data[begin..finish].fill(value);
            true
        }
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => unreachable!(),
    }
}

/// Packs full-range large numeric fills into unboxed storage before delegating other fills.
/// Kept separate from `fill_dense` so short fills keep the exact in-place fast path and size.
pub fn fill_dense_pack(elements: &mut ElementsKind, start: u32, end: u32, value: Value) -> bool {
    if start == 0
        && let ElementsKind::PackedValues(data) = elements
        && end as usize == data.len()
    {
        let finish = data.len();
        if let Some(integer) = value.as_i32() {
            *elements = ElementsKind::PackedI32(vec![integer; finish]);
            return true;
        }
        if value.is_number() {
            *elements = ElementsKind::PackedF64(vec![number_to_f64(value); finish]);
            return true;
        }
    }
    fill_dense(elements, start, end, value)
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
        ElementsKind::InlineI32 { len, data } => copy_slice(
            &mut data[..usize::from(*len).min(3)],
            source,
            target,
            length,
        ),
        ElementsKind::InlineValue(_) => true,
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
        ElementsKind::PackedI32(data) => Some(ElementsKind::PackedI32(data[lo..hi].to_vec())),
        ElementsKind::PackedF64(data) => Some(ElementsKind::PackedF64(data[lo..hi].to_vec())),
        ElementsKind::PackedValues(data) => Some(ElementsKind::PackedValues(data[lo..hi].to_vec())),
        ElementsKind::InlineI32 { len, data } => {
            let sliced = &ElementsKind::inline_i32_slice(*len, data)[lo..hi];
            if sliced.is_empty() {
                return Some(ElementsKind::Empty);
            }
            let mut out = [0; 3];
            out[..sliced.len()].copy_from_slice(sliced);
            Some(ElementsKind::InlineI32 {
                len: sliced.len() as u8,
                data: out,
            })
        }
        ElementsKind::InlineValue(v) => Some(if lo == hi {
            ElementsKind::Empty
        } else {
            ElementsKind::InlineValue(*v)
        }),
    }
}

/// Finds the first matching element at or after `from`, ignoring holes.
pub fn index_of_dense(
    elements: &ElementsKind,
    target: Value,
    from: u32,
    mode: IndexEqMode,
) -> Option<u32> {
    search::index_of_dense_pure(elements, target, from, mode)
}

/// Appends dense values, preserving or widening storage; returns the new length.
pub fn push_dense(elements: &mut ElementsKind, values: &[Value]) -> Option<u32> {
    let new_len = u32::try_from(elements.len() as usize + values.len()).ok()?;
    let len = elements.len();
    if let [value] = values
        && !matches!(elements, ElementsKind::Empty | ElementsKind::Sparse(_))
    {
        elements.set(len, *value);
        return Some(new_len);
    }
    splice_dense(elements, len, 0, values, u64::from(len)).map(|_| new_len)
}

/// Pops the last dense element, mapping a trailing hole to `undefined`.
pub fn pop_dense(elements: &mut ElementsKind) -> Option<Value> {
    match elements {
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
        ElementsKind::PackedI32(data) => data.pop().map(Value::from_i32),
        ElementsKind::PackedF64(data) => data.pop().map(Value::from_f64),
        ElementsKind::PackedValues(data) => data.pop().map(hole_to_undefined),
        ElementsKind::InlineI32 { len, data } => {
            let count = usize::from(*len);
            let value = *data.get(count.checked_sub(1)?)?;
            if count == 1 {
                *elements = ElementsKind::Empty;
            } else {
                *len = (count - 1) as u8;
            }
            Some(Value::from_i32(value))
        }
        ElementsKind::InlineValue(v) => {
            let value = *v;
            *elements = ElementsKind::Empty;
            Some(value)
        }
    }
}

/// Removes and returns the first dense element, mapping a leading hole to `undefined`.
pub fn shift_dense(elements: &mut ElementsKind) -> Option<Value> {
    match elements {
        ElementsKind::Empty | ElementsKind::Sparse(_) => None,
        ElementsKind::PackedI32(data) => take_first(data).map(Value::from_i32),
        ElementsKind::PackedF64(data) => take_first(data).map(Value::from_f64),
        ElementsKind::PackedValues(data) => take_first(data).map(hole_to_undefined),
        ElementsKind::InlineI32 { len, data } => {
            let n = usize::from(*len).min(3);
            let first = Value::from_i32(*data.first()?);
            if n <= 1 {
                *elements = ElementsKind::Empty;
            } else {
                data.copy_within(1..n, 0);
                *len = (n - 1) as u8;
            }
            Some(first)
        }
        ElementsKind::InlineValue(v) => {
            let value = *v;
            *elements = ElementsKind::Empty;
            Some(value)
        }
    }
}

/// Prepends dense values, preserving or widening storage; returns the new length.
pub fn unshift_dense(elements: &mut ElementsKind, values: &[Value]) -> Option<u32> {
    let new_len = u32::try_from(elements.len() as usize + values.len()).ok()?;
    let current_len = u64::from(elements.len());
    splice_dense(elements, 0, 0, values, current_len).map(|_| new_len)
}

/// Replaces `[start, start + delete_count)` with `items`, returning deleted elements.
pub fn splice_dense(
    elements: &mut ElementsKind,
    start: u32,
    delete_count: u32,
    items: &[Value],
    len: u64,
) -> Option<ElementsKind> {
    if u64::from(elements.len()) != len {
        return None;
    }
    let len = elements.len();
    let begin = start.min(len);
    let end = begin.saturating_add(delete_count).min(len);
    let begin = begin as usize;
    let end = end as usize;
    elements.materialize_vec();
    match elements {
        ElementsKind::Sparse(_) => None,
        ElementsKind::Empty => {
            if !items.is_empty() {
                *elements = kind_from_values(items);
            }
            Some(ElementsKind::Empty)
        }
        ElementsKind::PackedI32(data) => {
            let deleted = deleted_i32_kind(&data[begin..end]);
            if items.iter().all(|value| value.is_i32()) {
                replace_i32(data, begin, end, items);
            } else if items.iter().all(|value| value.is_number()) {
                let mut widened = i32_to_f64(data);
                let added: Vec<f64> = items.iter().map(|value| number_to_f64(*value)).collect();
                splice_copy(&mut widened, begin, end, &added);
                *elements = ElementsKind::PackedF64(widened);
            } else {
                let mut widened = i32_to_values(data);
                splice_copy(&mut widened, begin, end, items);
                *elements = ElementsKind::PackedValues(widened);
            }
            Some(deleted)
        }
        ElementsKind::PackedF64(data) => {
            let deleted = ElementsKind::PackedF64(data[begin..end].to_vec());
            if items.iter().all(|value| value.is_number()) {
                let added: Vec<f64> = items.iter().map(|value| number_to_f64(*value)).collect();
                splice_copy(data, begin, end, &added);
            } else {
                let mut widened = f64_to_values(data);
                splice_copy(&mut widened, begin, end, items);
                *elements = ElementsKind::PackedValues(widened);
            }
            Some(deleted)
        }
        ElementsKind::PackedValues(data) => {
            let deleted = kind_from_values(&data[begin..end]);
            splice_copy(data, begin, end, items);
            Some(deleted)
        }
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => unreachable!(),
    }
}

/// Deleted integers stay inline when they are few, so removing a few elements does not allocate.
fn deleted_i32_kind(data: &[i32]) -> ElementsKind {
    if data.is_empty() {
        return ElementsKind::Empty;
    }
    if data.len() <= 3 {
        let mut slots = [0; 3];
        slots[..data.len()].copy_from_slice(data);
        return ElementsKind::InlineI32 {
            len: data.len() as u8,
            data: slots,
        };
    }
    ElementsKind::PackedI32(data.to_vec())
}

/// Writes `items` over `data[begin..end]`, shifting only when the counts differ.
fn replace_i32(data: &mut Vec<i32>, begin: usize, end: usize, items: &[Value]) {
    match items {
        [] => drop(data.drain(begin..end)),
        [value] if begin == end => data.insert(begin, value.as_i32_unchecked()),
        _ if items.len() == end - begin => {
            for (slot, value) in data[begin..end].iter_mut().zip(items) {
                *slot = value.as_i32_unchecked();
            }
        }
        _ => {
            let added: Vec<i32> = items.iter().map(|value| value.as_i32_unchecked()).collect();
            splice_copy(data, begin, end, &added);
        }
    }
}

/// Replaces `data[begin..end]` with `added` without the generic drop glue of `Vec::splice`.
fn splice_copy<T: Copy>(data: &mut Vec<T>, begin: usize, end: usize, added: &[T]) {
    if added.len() == end - begin {
        data[begin..end].copy_from_slice(added);
        return;
    }
    let old_len = data.len();
    let new_len = old_len - (end - begin) + added.len();
    if new_len > old_len {
        data.resize(new_len, added[0]);
    }
    data.copy_within(end..old_len, begin + added.len());
    data.truncate(new_len);
    data[begin..begin + added.len()].copy_from_slice(added);
}

fn reverse_slice<T>(data: &mut [T]) -> bool {
    data.reverse();
    true
}

fn copy_slice<T: Copy>(data: &mut [T], source: usize, target: usize, length: usize) -> bool {
    data.copy_within(source..source + length, target);
    true
}

fn take_first<T: Copy>(data: &mut Vec<T>) -> Option<T> {
    if data.is_empty() {
        None
    } else {
        Some(data.remove(0))
    }
}

#[derive(Clone, Copy)]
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

fn string_view(strings: &StringArena, id: StringId) -> Option<StrView<'_>> {
    if !id.is_gc_managed() {
        if id.0 == 0 || id.0 > 128 {
            return Some(StrView::Latin1(&[]));
        }
        let index = (id.0 - 1) as usize;
        return Some(StrView::Latin1(&STATIC_LATIN1[index..=index]));
    }
    match strings.get(id) {
        Some(data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })) => {
            Some(StrView::Latin1(data.ascii_bytes().unwrap_or(&[])))
        }
        Some(JsStringData::Slice { parent, start, .. }) if *parent == StringId::EMPTY => Some(
            StrView::Latin1(strings.shared_text(*start).map_or(&[], str::as_bytes)),
        ),
        Some(JsStringData::Latin1 { bytes, .. }) => Some(StrView::Latin1(bytes)),
        Some(JsStringData::Utf16 { units, .. }) => Some(StrView::Utf16(units)),
        _ => None,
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

/// Compares flattened string handles by UTF-16 code units, matching JS `<`.
pub(crate) fn str_cmp(strings: &StringArena, left: StringId, right: StringId) -> Ordering {
    match (string_view(strings, left), string_view(strings, right)) {
        (Some(left_view), Some(right_view)) => compare_views(left_view, right_view),
        _ => strings.compare(left, right),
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

const POWERS_OF_TEN: [u64; 10] = {
    let mut powers = [1; 10];
    let mut index = 1;
    while index < powers.len() {
        powers[index] = powers[index - 1] * 10;
        index += 1;
    }
    powers
};
/// Set for everything but negative numbers, whose sign comes before all digits.
const NOT_NEGATIVE: u64 = 1 << 40;

/// Sorts integers by their decimal text. Writing that text for every comparison would take most
/// of the time, and the digits of a number fit in one word next to how many there are.
fn sort_i32_lex(data: &mut [i32]) {
    let mut keys: Vec<u64> = data.iter().map(|&value| i32_lex_key(value)).collect();
    // Only equal numbers have equal keys, so nobody can see which of them comes first.
    keys.sort_unstable();
    for (slot, key) in data.iter_mut().zip(keys) {
        *slot = i32_of_lex_key(key);
    }
}

/// Fills the digits up to ten, so that they compare like text. Of two that are equal then, as
/// for 1 and 10, the shorter number comes first.
fn i32_lex_key(value: i32) -> u64 {
    let magnitude = value.unsigned_abs();
    let last = magnitude.checked_ilog10().unwrap_or(0) as usize;
    let digits = u64::from(magnitude) * POWERS_OF_TEN[9 - last];
    let sign = if value < 0 { 0 } else { NOT_NEGATIVE };
    sign | (digits << 4) | last as u64
}

fn i32_of_lex_key(key: u64) -> i32 {
    let last = (key & 0xF) as usize;
    let digits = (key & (NOT_NEGATIVE - 1)) >> 4;
    let magnitude = (digits / POWERS_OF_TEN[9 - last]) as i64;
    let value = if key < NOT_NEGATIVE {
        -magnitude
    } else {
        magnitude
    };
    value as i32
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

fn i32_to_f64(data: &[i32]) -> Vec<f64> {
    data.iter().map(|&item| f64::from(item)).collect()
}

fn i32_to_values(data: &[i32]) -> Vec<Value> {
    data.iter().map(|&item| Value::from_i32(item)).collect()
}

fn f64_to_values(data: &[f64]) -> Vec<Value> {
    data.iter().map(|&item| Value::from_f64(item)).collect()
}

pub(crate) fn kind_from_values(values: &[Value]) -> ElementsKind {
    if values.is_empty() {
        return ElementsKind::Empty;
    }
    match values {
        [a] if a.is_i32() => {
            return ElementsKind::InlineI32 {
                len: 1,
                data: [a.as_i32_unchecked(), 0, 0],
            };
        }
        [a] if !a.is_empty() => return ElementsKind::InlineValue(*a),
        [a, b] if a.is_i32() && b.is_i32() => {
            return ElementsKind::InlineI32 {
                len: 2,
                data: [a.as_i32_unchecked(), b.as_i32_unchecked(), 0],
            };
        }
        [a, b, c] if a.is_i32() && b.is_i32() && c.is_i32() => {
            return ElementsKind::InlineI32 {
                len: 3,
                data: [
                    a.as_i32_unchecked(),
                    b.as_i32_unchecked(),
                    c.as_i32_unchecked(),
                ],
            };
        }
        _ => {}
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
    ElementsKind::PackedValues(copy_values(values))
}

fn finish_i32_values(
    exact_len: usize,
    ints: Vec<i32>,
    first: Value,
    iter: &mut impl Iterator<Item = Value>,
) -> ElementsKind {
    let mut vals = Vec::with_capacity(exact_len);
    vals.extend(ints.into_iter().map(Value::from_i32));
    vals.push(first);
    vals.extend(iter);
    ElementsKind::PackedValues(vals)
}

fn finish_f64_values(
    exact_len: usize,
    floats: Vec<f64>,
    first: Value,
    iter: &mut impl Iterator<Item = Value>,
) -> ElementsKind {
    let mut vals = Vec::with_capacity(exact_len);
    vals.extend(floats.into_iter().map(Value::from_f64));
    vals.push(first);
    vals.extend(iter);
    ElementsKind::PackedValues(vals)
}

fn finish_i32_f64(
    exact_len: usize,
    ints: Vec<i32>,
    first: f64,
    iter: &mut impl Iterator<Item = Value>,
) -> ElementsKind {
    let mut floats = Vec::with_capacity(exact_len);
    floats.extend(ints.into_iter().map(f64::from));
    floats.push(first);
    while let Some(rest) = iter.next() {
        if let Some(n) = rest.as_f64() {
            floats.push(n);
        } else {
            return finish_f64_values(exact_len, floats, rest, iter);
        }
    }
    ElementsKind::PackedF64(floats)
}

pub(crate) fn kind_from_exact_iter(
    exact_len: usize,
    mut iter: impl Iterator<Item = Value>,
) -> ElementsKind {
    if exact_len == 0 {
        return ElementsKind::Empty;
    }
    if exact_len <= 3 {
        let mut buf = [Value::UNDEFINED; 3];
        let mut n = 0;
        while n < exact_len {
            let Some(v) = iter.next() else { break };
            buf[n] = v;
            n += 1;
        }
        return kind_from_values(&buf[..n]);
    }
    let Some(first) = iter.next() else {
        return ElementsKind::Empty;
    };
    if first.is_i32() {
        let mut ints = Vec::with_capacity(exact_len);
        ints.push(first.as_i32_unchecked());
        while let Some(v) = iter.next() {
            if v.is_i32() {
                ints.push(v.as_i32_unchecked());
            } else if v.is_f64() {
                return finish_i32_f64(exact_len, ints, v.as_f64_unchecked(), &mut iter);
            } else {
                return finish_i32_values(exact_len, ints, v, &mut iter);
            }
        }
        return ElementsKind::PackedI32(ints);
    }
    if first.is_f64() {
        let mut floats = Vec::with_capacity(exact_len);
        floats.push(first.as_f64_unchecked());
        while let Some(v) = iter.next() {
            if let Some(n) = v.as_f64() {
                floats.push(n);
            } else {
                return finish_f64_values(exact_len, floats, v, &mut iter);
            }
        }
        return ElementsKind::PackedF64(floats);
    }
    let mut vals = Vec::with_capacity(exact_len);
    vals.push(first);
    vals.extend(iter);
    ElementsKind::PackedValues(vals)
}

/// As `kind_from_values`, but a `Vec` that becomes `PackedValues` is kept as it is instead
/// of being copied again. It is not shrunk, so a collected vector keeps its grown capacity.
pub(crate) fn kind_from_values_owned(values: Vec<Value>) -> ElementsKind {
    if values.len() > 3 && !values.iter().all(|value| value.is_number()) {
        return ElementsKind::PackedValues(values);
    }
    kind_from_values(&values)
}

/// Most literals are short, and a bulk copy in Wasm leaves the compiled code even for a single
/// value. Appending one after the other stays inside.
fn copy_values(values: &[Value]) -> Vec<Value> {
    const FEW: usize = 8;
    if values.len() > FEW {
        return values.to_vec();
    }
    let mut copy = Vec::with_capacity(values.len());
    for &value in values {
        copy.push(value);
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::boxed::Box;
    use alloc::string::ToString;
    use crate::heap::Heap;
    use crate::value::{ObjectId, SymbolId};
    use crate::bigint::BigInt;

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
        ElementsKind::Sparse(Box::default())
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
            ElementsKind::InlineI32 { len, data } => {
                assert_eq!(ElementsKind::inline_i32_slice(*len, data), expected)
            }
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
            ElementsKind::InlineValue(value) => {
                assert_eq!(core::slice::from_ref(value), expected)
            }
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
    fn sort_default_lex_numbers_match_number_to_string() {
        let mut vm = Vm::new();
        let mut int_data = ints(&[10, 2, -1, 0, 100, -20, i32::MIN, i32::MAX]);
        assert!(sort_default_lex(&mut int_data, &mut vm).unwrap());
        assert_i32(&int_data, &[-1, -20, i32::MIN, 0, 10, 100, 2, i32::MAX]);
        let mut many: Vec<i32> = (-1200..1200).chain((0..31).map(|bit| 1 << bit)).collect();
        many.extend([999_999_999, 1_000_000_000, -1_000_000_000, 0, 7]);
        let mut expected = many.clone();
        expected.sort_by_key(ToString::to_string);
        let mut many = ints(&many);
        assert!(sort_default_lex(&mut many, &mut vm).unwrap());
        assert_i32(&many, &expected);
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
        assert!(sort_default_lex(&mut float_data, &mut vm).unwrap());
        let data = f64_data(&float_data);
        assert_eq!(data[0], f64::NEG_INFINITY);
        assert!(data[1] == 0.0 && data[1].is_sign_negative());
        assert!(data[2] == 0.0 && data[2].is_sign_positive());
        assert_eq!(&data[3..7], &[1.5, 10.0, 2.0, f64::INFINITY]);
        assert!(data[7].is_nan());
    }

    #[test]
    fn sort_default_lex_packed_values_compares_primitives_and_specials() {
        let mut vm = Vm::new();
        let two = string(&mut vm.heap, "2");
        let acute = string(&mut vm.heap, "é");
        let wide = string(&mut vm.heap, "\u{100}");
        let big = Value::from_bigint(vm.heap.alloc_bigint(BigInt::from(12)));
        let mut input = vec![Value::from_i32(10), two, Value::from_i32(2)];
        input.extend([Value::TRUE, Value::NULL, Value::UNDEFINED]);
        input.extend([Value::EMPTY, acute, wide, big]);
        let mut elements = packed(&input);
        assert!(sort_default_lex(&mut elements, &mut vm).unwrap());
        let mut expected = vec![Value::from_i32(10), big, two, Value::from_i32(2)];
        expected.extend([Value::NULL, Value::TRUE, acute, wide]);
        expected.extend([Value::UNDEFINED, Value::EMPTY]);
        assert_values(&elements, &expected);
    }

    #[test]
    fn sort_default_lex_compares_utf16_units_and_flattens_ropes() {
        let mut vm = Vm::new();
        let a = string(&mut vm.heap, "a");
        let ab = string(&mut vm.heap, "ab");
        let wide = string(&mut vm.heap, "a\u{100}");
        let left = vm.heap.strings.intern_latin1(b"a");
        let right = vm.heap.strings.intern_latin1(b"b");
        let rope = Value::from_string(vm.heap.strings.rope(left, right));
        let z = string(&mut vm.heap, "z");
        let mut elements = packed(&[z, wide, rope, ab, a]);
        assert!(sort_default_lex(&mut elements, &mut vm).unwrap());
        assert_values(&elements, &[a, rope, ab, wide, z]);
    }

    #[test]
    fn sort_default_lex_leaves_objects_and_symbols_to_the_generic_path() {
        let mut vm = Vm::new();
        let object = Value::from_object(ObjectId::from_raw(1).unwrap());
        let mut elements = packed(&[Value::from_i32(2), object, Value::from_i32(1)]);
        assert!(!sort_default_lex(&mut elements, &mut vm).unwrap());
        assert_values(&elements, &[Value::from_i32(2), object, Value::from_i32(1)]);
        let symbol = Value::from_symbol(SymbolId(40));
        let mut with_symbol = packed(&[symbol, Value::from_i32(1)]);
        assert!(!sort_default_lex(&mut with_symbol, &mut vm).unwrap());
        assert!(!sort_default_lex(&mut sparse(), &mut vm).unwrap());
        assert!(sort_default_lex(&mut ElementsKind::Empty, &mut vm).unwrap());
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
    fn fill_dense_packs_full_numeric_packed_values() {
        let mut values = packed(&[Value::EMPTY; 128]);
        assert!(fill_dense_pack(&mut values, 0, 128, Value::from_i32(7)));
        let data = match &values {
            ElementsKind::PackedI32(data) => data,
            other => panic!("expected PackedI32, got {other:?}"),
        };
        assert_eq!(data.len(), 128);
        assert!(data.iter().all(|&value| value == 7));

        let mut values = packed(&[Value::EMPTY; 128]);
        assert!(fill_dense_pack(&mut values, 0, 128, Value::from_f64(-0.0)));
        let data = f64_data(&values);
        assert_eq!(data.len(), 128);
        assert!(data[0].is_sign_negative());
        assert!(data.iter().all(|value| value.is_sign_negative()));

        let mut values = packed(&[Value::EMPTY; 128]);
        assert!(fill_dense_pack(&mut values, 1, 127, Value::from_i32(7)));
        let data = match &values {
            ElementsKind::PackedValues(data) => data,
            other => panic!("expected PackedValues, got {other:?}"),
        };
        assert_eq!(data.len(), 128);
        assert_eq!(data[0], Value::EMPTY);
        assert_eq!(data[127], Value::EMPTY);
        assert!(
            data[1..127]
                .iter()
                .all(|&value| value == Value::from_i32(7))
        );

        let mut values = packed(&[Value::EMPTY; 128]);
        assert!(fill_dense_pack(&mut values, 0, 128, Value::TRUE));
        assert_values(&values, &[Value::TRUE; 128]);

        let mut values = packed(&[Value::EMPTY; 16]);
        assert!(fill_dense(&mut values, 0, 16, Value::from_i32(0)));
        assert!(matches!(values, ElementsKind::PackedValues(_)));
        assert_values(&values, &[Value::from_i32(0); 16]);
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
        let deleted = splice_dense(&mut values, 1, 2, &i32_values(&[9]), 4).unwrap();
        assert_i32(&deleted, &[2, 3]);
        assert_i32(&values, &[1, 9, 4]);
        let deleted = splice_dense(&mut values, 0, 0, &i32_values(&[0, 1]), 3).unwrap();
        assert!(matches!(deleted, ElementsKind::Empty));
        assert_i32(&values, &[0, 1, 1, 9, 4]);
        let deleted = splice_dense(&mut values, 2, 1, &[Value::from_f64(2.5)], 5).unwrap();
        assert_i32(&deleted, &[1]);
        assert_f64(&values, &[0.0, 1.0, 2.5, 9.0, 4.0]);
        let deleted = splice_dense(&mut values, 4, 5, &[Value::TRUE], 5).unwrap();
        assert_f64(&deleted, &[4.0]);
        let mut expected = vec![Value::from_f64(0.0), Value::from_f64(1.0)];
        expected.extend([Value::from_f64(2.5), Value::from_f64(9.0), Value::TRUE]);
        assert_values(&values, &expected);
        let mut values = packed(&[Value::from_i32(1), Value::EMPTY, Value::from_i32(3)]);
        let deleted = splice_dense(&mut values, 0, 2, &[Value::NULL], 3).unwrap();
        assert_values(&deleted, &[Value::from_i32(1), Value::EMPTY]);
        assert_values(&values, &[Value::NULL, Value::from_i32(3)]);
        let mut empty = ElementsKind::Empty;
        let deleted = splice_dense(&mut empty, 0, 0, &i32_values(&[5]), 0).unwrap();
        assert!(matches!(deleted, ElementsKind::Empty));
        assert_i32(&empty, &[5]);
        assert!(splice_dense(&mut sparse(), 0, 0, &[], 0).is_none());
    }

    #[test]
    fn splice_dense_replaces_in_place_and_keeps_small_deleted_inline() {
        let mut values = ints(&[1, 2, 3, 4]);
        let deleted = splice_dense(&mut values, 1, 1, &i32_values(&[9]), 4).unwrap();
        assert!(matches!(deleted, ElementsKind::InlineI32 { len: 1, .. }));
        assert_i32(&deleted, &[2]);
        assert_i32(&values, &[1, 9, 3, 4]);
        let mut values = packed(&[Value::TRUE, Value::NULL]);
        let deleted = splice_dense(&mut values, 0, 1, &[Value::FALSE], 2).unwrap();
        assert_values(&deleted, &[Value::TRUE]);
        assert_values(&values, &[Value::FALSE, Value::NULL]);
        let mut values = ints(&[1, 2, 3]);
        let deleted = splice_dense(&mut values, 0, 2, &i32_values(&[7, 8, 9, 10]), 3).unwrap();
        assert!(matches!(deleted, ElementsKind::InlineI32 { len: 2, .. }));
        assert_i32(&deleted, &[1, 2]);
        assert_i32(&values, &[7, 8, 9, 10, 3]);
    }

    #[test]
    fn splice_copy_grows_capacity_amortized() {
        let mut data: Vec<i32> = Vec::new();
        let mut capacity_changes = 0;
        let mut last = data.capacity();
        for value in 0..1024 {
            splice_copy(&mut data, 0, 0, &[value]);
            if data.capacity() != last {
                capacity_changes += 1;
                last = data.capacity();
            }
        }
        assert_eq!(data.len(), 1024);
        assert_eq!(data[0], 1023);
        assert!(
            capacity_changes <= 16,
            "capacity changed {capacity_changes} times"
        );
    }

    #[test]
    fn sort_default_lex_orders_short_strings_and_still_charges_long_ones() {
        let mut vm = Vm::new();
        let [a, b, c, ab, aa] = ["a", "b", "c", "ab", "aa"].map(|text| string(&mut vm.heap, text));
        let mut elements = packed(&[b, a, ab, a, c]);
        assert!(sort_default_lex(&mut elements, &mut vm).unwrap());
        assert_values(&elements, &[a, a, ab, b, c]);
        let long = string(&mut vm.heap, &"x".repeat(300));
        let mut elements = packed(&[long, a, aa]);
        assert!(sort_default_lex(&mut elements, &mut vm).unwrap());
        assert_values(&elements, &[a, aa, long]);
    }
}
