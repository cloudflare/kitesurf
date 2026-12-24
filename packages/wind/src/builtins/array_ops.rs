// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure dense-array operations and stable fallible sort kernels.

use core::cmp::Ordering;

use crate::error::{ErrorKind, JsError};
use crate::heap::ElementsKind;
use crate::string::{StringArena, StringKind};
use crate::value::{StringId, Value};
use crate::vm::Vm;
use crate::vm::ops::string_compare_work;

mod search;
#[cfg(test)]
mod search_tests;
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
                keys.push(SortKey::Owned(buffer.format(value).to_owned()));
            }
            sort_with_keys(data, &keys, vm)?;
            Ok(true)
        }
        ElementsKind::PackedValues(data) => {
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
            let deleted = ElementsKind::PackedI32(data[begin..end].to_vec());
            if items.iter().all(|value| value.is_i32()) {
                let mut added = items.iter().map(|value| value.as_i32_unchecked());
                drop(data.splice(begin..end, &mut added));
            } else if items.iter().all(|value| value.is_number()) {
                let mut widened = i32_to_f64(data);
                let added = items.iter().map(|value| number_to_f64(*value));
                drop(widened.splice(begin..end, added));
                *elements = ElementsKind::PackedF64(widened);
            } else {
                let mut widened = i32_to_values(data);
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
                let mut widened = f64_to_values(data);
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
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => unreachable!(),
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

fn take_first<T: Copy>(data: &mut Vec<T>) -> Option<T> {
    if data.is_empty() {
        None
    } else {
        Some(data.remove(0))
    }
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

/// Returns `0..len` ordered by `cmp`, ties broken by the original index so the unstable
/// sort matches a stable one.
#[inline]
pub(crate) fn sort_indices_stable<F: FnMut(usize, usize) -> Ordering>(
    len: usize,
    mut cmp: F,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    order.sort_unstable_by(|&left, &right| cmp(left, right).then_with(|| left.cmp(&right)));
    order
}

fn sort_with_keys<T: Copy>(values: &mut [T], keys: &[SortKey], vm: &mut Vm) -> Result<(), JsError> {
    let mut failure = None;
    let order = sort_indices_stable(keys.len(), |left, right| {
        match compare_lex_keys(&keys[left], &keys[right], vm) {
            Ok(ordering) => ordering,
            Err(error) => {
                failure.get_or_insert(error);
                Ordering::Equal
            }
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let sorted: Vec<T> = order.iter().map(|&index| values[index]).collect();
    values.copy_from_slice(&sorted);
    Ok(())
}

fn view_len(view: StrView<'_>) -> u32 {
    match view {
        StrView::Latin1(bytes) => u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        StrView::Utf16(units) => u32::try_from(units.len()).unwrap_or(u32::MAX),
    }
}

fn owned_len(text: &str) -> u32 {
    u32::try_from(text.len()).unwrap_or(u32::MAX)
}

fn string_len(strings: &StringArena, id: StringId) -> u32 {
    string_view(strings, id).map_or_else(|| strings.len(id), view_len)
}

fn compare_str_owned(strings: &StringArena, id: StringId, owned: &str) -> Ordering {
    if let Some(view) = string_view(strings, id) {
        return compare_views(view, StrView::Latin1(owned.as_bytes()));
    }
    if owned.is_ascii()
        && let Some(crate::string::Text::Wide(wide)) = strings.text(id)
    {
        return wide.cmp_latin1(owned.as_bytes());
    }
    strings
        .code_units(id)
        .iter()
        .copied()
        .cmp(owned.encode_utf16())
}

fn compare_lex_keys(left: &SortKey, right: &SortKey, vm: &mut Vm) -> Result<Ordering, JsError> {
    let left_rank = left.rank();
    let right_rank = right.rank();
    if left_rank != right_rank {
        return Ok(left_rank.cmp(&right_rank));
    }
    let work = {
        let strings = &vm.heap.strings;
        match (left, right) {
            (SortKey::Str(a), SortKey::Str(b)) => {
                if a == b {
                    return Ok(Ordering::Equal);
                }
                string_compare_work(string_len(strings, *a), string_len(strings, *b))
            }
            (SortKey::Str(a), SortKey::Owned(b)) => {
                string_compare_work(string_len(strings, *a), owned_len(b))
            }
            (SortKey::Owned(a), SortKey::Str(b)) => {
                string_compare_work(owned_len(a), string_len(strings, *b))
            }
            (SortKey::Owned(a), SortKey::Owned(b)) => {
                if a == b {
                    return Ok(Ordering::Equal);
                }
                string_compare_work(owned_len(a), owned_len(b))
            }
            _ => 0,
        }
    };
    if work > 0 {
        vm.charge_work(work)?;
    }
    let strings = &vm.heap.strings;
    Ok(match (left, right) {
        (SortKey::Str(a), SortKey::Str(b)) => str_cmp(strings, *a, *b),
        (SortKey::Str(a), SortKey::Owned(b)) => compare_str_owned(strings, *a, b),
        (SortKey::Owned(a), SortKey::Str(b)) => compare_str_owned(strings, *b, a).reverse(),
        (SortKey::Owned(a), SortKey::Owned(b)) => a.as_bytes().cmp(b.as_bytes()),
        _ => Ordering::Equal,
    })
}

fn lex_key(value: Value, vm: &mut Vm) -> Result<Option<SortKey>, JsError> {
    if value.is_empty() {
        return Ok(Some(SortKey::Hole));
    }
    if value.is_undefined() {
        return Ok(Some(SortKey::Undefined));
    }
    if let Some(id) = value.as_string() {
        let pending = vm
            .heap
            .strings
            .get(id)
            .is_some_and(|data| match &data.kind {
                StringKind::Rope { .. } => true,
                StringKind::Slice { parent, .. } => parent.is_gc_managed(),
                _ => false,
            });
        if pending {
            let len = vm.heap.strings.len(id);
            vm.charge_work(u64::from(len).max(1))?;
        }
        vm.heap.strings.flatten(id);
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
        let Some(big) = vm.heap.bigint(id) else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "bigint handle is not live",
            ));
        };
        return Ok(Some(SortKey::Owned(big.to_string())));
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

fn string_view(strings: &StringArena, id: StringId) -> Option<StrView<'_>> {
    if !id.is_gc_managed() {
        if id.0 == 0 || id.0 > 128 {
            return Some(StrView::Latin1(&[]));
        }
        let index = (id.0 - 1) as usize;
        return Some(StrView::Latin1(&STATIC_LATIN1[index..=index]));
    }
    match strings.get(id).map(|data| &data.kind) {
        Some(StringKind::Ascii(text)) => Some(StrView::Latin1(text.as_bytes())),
        Some(StringKind::Slice { parent, start, .. }) if *parent == StringId::EMPTY => Some(
            StrView::Latin1(strings.shared_text(*start).map_or(&[], str::as_bytes)),
        ),
        Some(StringKind::Latin1(bytes)) => Some(StrView::Latin1(bytes)),
        Some(StringKind::Utf16(units)) => Some(StrView::Utf16(units)),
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
        assert_i32(&deleted, &[]);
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
}
