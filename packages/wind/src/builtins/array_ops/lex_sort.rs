// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sort keys for the default lexicographic sort: what each element compares as, and how two
//! keys are ordered while charging the fuel that long string comparisons cost.

use core::cmp::Ordering;
use alloc::vec;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::{ErrorKind, JsError};
use crate::string::StringArena;
use crate::value::{StringId, Value};
use crate::vm::Vm;
use crate::vm::ops::string_compare_work;

use super::{StrView, compare_views, str_cmp, string_view};

/// Longest primitive text kept inline in a key; longer text (BigInt) copies into a String.
const INLINE_KEY: usize = 24;

pub(crate) enum SortKey {
    /// A flattened string handle next to the code unit count its comparisons charge for.
    Str(StringId, u32),
    Owned(String),
    Inline {
        len: u8,
        bytes: [u8; INLINE_KEY],
    },
    Undefined,
    Hole,
}

impl SortKey {
    fn rank(&self) -> u8 {
        match self {
            Self::Str(..) | Self::Owned(_) | Self::Inline { .. } => 0,
            Self::Undefined => 1,
            Self::Hole => 2,
        }
    }

    /// Keeps short ASCII text inline and copies longer text into a String.
    pub(crate) fn text(text: &str) -> Self {
        let bytes = text.as_bytes();
        if text.is_ascii() && bytes.len() <= INLINE_KEY {
            let mut inline = [0u8; INLINE_KEY];
            inline[..bytes.len()].copy_from_slice(bytes);
            return Self::Inline {
                len: bytes.len() as u8,
                bytes: inline,
            };
        }
        Self::Owned(text.to_owned())
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Owned(text) => Some(text),
            Self::Inline { len, bytes } => core::str::from_utf8(&bytes[..usize::from(*len)]).ok(),
            _ => None,
        }
    }

    fn text_len(&self) -> u32 {
        match self {
            Self::Str(_, len) => *len,
            Self::Owned(text) => owned_len(text),
            Self::Inline { len, .. } => u32::from(*len),
            _ => 0,
        }
    }
}

/// Stable merge sort over indices that stops at the first comparator error, so a failed
/// fuel charge unwinds without leaving an in-flight sort with a broken order.
fn merge_sort_indices(
    order: &mut [usize],
    scratch: &mut [usize],
    cmp: &mut dyn FnMut(usize, usize) -> Result<Ordering, JsError>,
) -> Result<(), JsError> {
    let len = order.len();
    if len < 2 {
        return Ok(());
    }
    let mid = len / 2;
    let (left, right) = order.split_at_mut(mid);
    merge_sort_indices(left, &mut scratch[..mid], cmp)?;
    merge_sort_indices(right, &mut scratch[mid..len], cmp)?;
    let mut left_index = 0;
    let mut right_index = mid;
    for slot in &mut scratch[..len] {
        let take_left = if left_index == mid {
            false
        } else if right_index == len {
            true
        } else {
            cmp(order[left_index], order[right_index])? != Ordering::Greater
        };
        if take_left {
            *slot = order[left_index];
            left_index += 1;
        } else {
            *slot = order[right_index];
            right_index += 1;
        }
    }
    order.copy_from_slice(&scratch[..len]);
    Ok(())
}

/// Returns `0..len` ordered by a fallible comparator, ties broken by the original index.
fn sort_indices_fallible_dyn(
    len: usize,
    cmp: &mut dyn FnMut(usize, usize) -> Result<Ordering, JsError>,
) -> Result<Vec<usize>, JsError> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut scratch = vec![0usize; len];
    merge_sort_indices(&mut order, &mut scratch, cmp)?;
    Ok(order)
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

/// Orders keys that are all strings too short to charge fuel, reading each string's view once
/// instead of looking the arena up again for every comparison. `None` for any other key.
fn short_string_order(keys: &[SortKey], vm: &Vm) -> Option<Vec<usize>> {
    const FREE_LEN: u32 = 256;
    let strings = &vm.heap.strings;
    let mut views = Vec::with_capacity(keys.len());
    for key in keys {
        match key {
            SortKey::Str(id, len) if *len <= FREE_LEN => views.push(string_view(strings, *id)?),
            _ => return None,
        }
    }
    Some(sort_indices_stable(keys.len(), |left, right| {
        compare_views(views[left], views[right])
    }))
}

pub(crate) fn sort_with_keys<T: Copy>(
    values: &mut [T],
    keys: &[SortKey],
    vm: &mut Vm,
) -> Result<(), JsError> {
    let order = match short_string_order(keys, vm) {
        Some(order) => order,
        None => sort_indices_fallible_dyn(keys.len(), &mut |left, right| {
            compare_lex_keys(&keys[left], &keys[right], vm)
        })?,
    };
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

/// Sorts flat strings of at most 256 code units in one buffer without building `SortKey`s,
/// falling back whenever any element is non-string, longer, or needs rope flattening.
pub(super) fn try_sort_short_strings(values: &mut [Value], strings: &StringArena) -> bool {
    const FREE_LEN: u32 = 256;
    if values.is_empty() {
        return true;
    }
    if values.len() == 1 {
        return false;
    }
    let mut entries: Vec<(StrView<'_>, usize, Value)> = Vec::with_capacity(values.len());
    for (index, &value) in values.iter().enumerate() {
        let Some(id) = value.as_string() else {
            return false;
        };
        let Some(view) = string_view(strings, id) else {
            return false;
        };
        if view_len(view) > FREE_LEN {
            return false;
        }
        entries.push((view, index, value));
    }
    entries.sort_unstable_by(|a, b| compare_views(a.0, b.0).then_with(|| a.1.cmp(&b.1)));
    for (slot, (_, _, value)) in values.iter_mut().zip(entries) {
        *slot = value;
    }
    true
}

/// Flattens a string used as a sort key, charging the work a rope of its length costs.
pub(crate) fn flatten_sort_string(vm: &mut Vm, id: StringId) -> Result<u32, JsError> {
    if let Some(view) = string_view(&vm.heap.strings, id) {
        return Ok(view_len(view));
    }
    flatten_rope_sort_string(vm, id)
}

#[cold]
#[inline(never)]
fn flatten_rope_sort_string(vm: &mut Vm, id: StringId) -> Result<u32, JsError> {
    if vm
        .heap
        .strings
        .get(id)
        .is_some_and(|data| data.has_children())
    {
        let len = vm.heap.strings.len(id);
        vm.charge_work(u64::from(len).max(1))?;
    }
    vm.heap.strings.flatten(id);
    Ok(string_len(&vm.heap.strings, id))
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
    if matches!((left, right), (SortKey::Str(a, _), SortKey::Str(b, _)) if a == b) {
        return Ok(Ordering::Equal);
    }
    if matches!((left, right), (SortKey::Owned(a), SortKey::Owned(b)) if a == b) {
        return Ok(Ordering::Equal);
    }
    let work = match (left, right) {
        (SortKey::Str(_, la), SortKey::Str(_, lb)) => string_compare_work(*la, *lb),
        _ => string_compare_work(left.text_len(), right.text_len()),
    };
    if work > 0 {
        vm.charge_work(work)?;
    }
    let strings = &vm.heap.strings;
    Ok(match (left, right) {
        (SortKey::Str(a, _), SortKey::Str(b, _)) => str_cmp(strings, *a, *b),
        (SortKey::Str(a, _), other) => match other.as_str() {
            Some(text) => compare_str_owned(strings, *a, text),
            None => Ordering::Equal,
        },
        (other, SortKey::Str(b, _)) => match other.as_str() {
            Some(text) => compare_str_owned(strings, *b, text).reverse(),
            None => Ordering::Equal,
        },
        _ => match (left.as_str(), right.as_str()) {
            (Some(a), Some(b)) => a.as_bytes().cmp(b.as_bytes()),
            _ => Ordering::Equal,
        },
    })
}

pub(crate) fn lex_key(value: Value, vm: &mut Vm) -> Result<Option<SortKey>, JsError> {
    if value.is_empty() {
        return Ok(Some(SortKey::Hole));
    }
    if value.is_undefined() {
        return Ok(Some(SortKey::Undefined));
    }
    if let Some(id) = value.as_string() {
        return Ok(Some(SortKey::Str(id, flatten_sort_string(vm, id)?)));
    }
    if let Some(integer) = value.as_i32() {
        let mut buffer = ryu_js::Buffer::new();
        return Ok(Some(SortKey::text(buffer.format(f64::from(integer)))));
    }
    if value.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        return Ok(Some(SortKey::text(buffer.format(value.as_f64_unchecked()))));
    }
    if let Some(flag) = value.as_bool() {
        return Ok(Some(SortKey::text(if flag { "true" } else { "false" })));
    }
    if value.is_null() {
        return Ok(Some(SortKey::text("null")));
    }
    if let Some(id) = value.as_bigint() {
        let Some(big) = vm.heap.bigint(id) else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "bigint handle is not live",
            ));
        };
        return Ok(Some(SortKey::text(&big.to_string())));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use crate::builtins::array_ops::sort_default_lex;
    use crate::heap::ElementsKind;
    use crate::vm::FUEL_EXHAUSTED_MESSAGE;

    fn mixed_texts() -> Vec<String> {
        let mut texts = Vec::with_capacity(64);
        for index in 0..64 {
            if index % 2 == 0 {
                texts.push(format!("a{index:02}"));
            } else {
                texts.push(format!("b{index:02}{}", "x".repeat(300)));
            }
        }
        texts
    }

    fn to_values(vm: &mut Vm, texts: &[String]) -> Vec<Value> {
        texts
            .iter()
            .map(|text| Value::from_string(vm.heap.strings.intern_str(text.as_str())))
            .collect()
    }

    fn packed_values(elements: &ElementsKind) -> &[Value] {
        match elements {
            ElementsKind::PackedValues(data) => data,
            other => panic!("expected PackedValues, got {other:?}"),
        }
    }

    #[test]
    fn sort_with_keys_propagates_fuel_error_without_panicking_or_mutating() {
        let texts = mixed_texts();
        let mut vm = Vm::new();
        let values = to_values(&mut vm, &texts);
        let mut elements = ElementsKind::PackedValues(values.clone());
        vm.reset_fuel(10);
        let error = sort_default_lex(&mut elements, &mut vm).expect_err("tight fuel");
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(packed_values(&elements), values.as_slice());
    }

    #[test]
    fn sort_with_keys_orders_mixed_short_and_long_strings_lexicographically() {
        let texts = mixed_texts();
        let mut expected = texts.clone();
        expected.sort();
        let mut vm = Vm::new();
        let values = to_values(&mut vm, &texts);
        let mut elements = ElementsKind::PackedValues(values);
        vm.reset_fuel(1_000_000);
        assert!(sort_default_lex(&mut elements, &mut vm).expect("enough fuel"));
        let actual: Vec<String> = packed_values(&elements)
            .iter()
            .map(|value| {
                let id = value.as_string().expect("string");
                vm.heap.strings.name_text(id)
            })
            .collect();
        assert_eq!(actual, expected);
    }

    fn value_label(vm: &mut Vm, value: Value) -> String {
        if value.is_empty() {
            return "hole".to_owned();
        }
        if value.is_undefined() {
            return "undefined".to_owned();
        }
        if let Some(id) = value.as_string() {
            return format!("str:{}", vm.heap.strings.name_text(id));
        }
        if let Some(integer) = value.as_i32() {
            return format!("i32:{integer}");
        }
        if let Some(flag) = value.as_bool() {
            return format!("bool:{flag}");
        }
        if value.is_null() {
            return "null".to_owned();
        }
        "other".to_owned()
    }

    fn sized_values(vm: &mut Vm, len: usize, count: usize) -> Vec<Value> {
        (0..count)
            .map(|index| {
                let prefix = format!("{index:03}");
                let text = format!("{prefix}{}", "x".repeat(len - prefix.len()));
                Value::from_string(vm.heap.strings.intern_str(&text))
            })
            .collect()
    }

    #[test]
    fn sort_with_keys_handles_empty_single_and_equal_keys_stably() {
        let mut vm = Vm::new();
        let mut empty = ElementsKind::PackedValues(Vec::new());
        assert!(sort_default_lex(&mut empty, &mut vm).expect("empty"));
        assert!(packed_values(&empty).is_empty());

        let one = Value::from_i32(7);
        let mut single = ElementsKind::PackedValues(vec![one]);
        assert!(sort_default_lex(&mut single, &mut vm).expect("single"));
        assert_eq!(packed_values(&single), &[one]);

        let text = Value::from_string(vm.heap.strings.intern_str("1"));
        let mut equal =
            ElementsKind::PackedValues(vec![Value::from_i32(1), text, Value::from_i32(1), text]);
        assert!(sort_default_lex(&mut equal, &mut vm).expect("equal"));
        let labels: Vec<String> = packed_values(&equal)
            .iter()
            .map(|&value| value_label(&mut vm, value))
            .collect();
        assert_eq!(labels, ["i32:1", "str:1", "i32:1", "str:1"]);
    }

    #[test]
    fn sort_with_keys_orders_mixed_primitives_undefined_and_holes() {
        let mut vm = Vm::new();
        let one = Value::from_string(vm.heap.strings.intern_str("1"));
        let input = vec![
            Value::from_i32(10),
            Value::from_i32(9),
            one,
            Value::TRUE,
            Value::NULL,
            Value::UNDEFINED,
            Value::EMPTY,
        ];
        let mut elements = ElementsKind::PackedValues(input);
        assert!(sort_default_lex(&mut elements, &mut vm).expect("mixed"));
        let labels: Vec<String> = packed_values(&elements)
            .iter()
            .map(|&value| value_label(&mut vm, value))
            .collect();
        assert_eq!(
            labels,
            [
                "str:1",
                "i32:10",
                "i32:9",
                "null",
                "bool:true",
                "undefined",
                "hole"
            ]
        );
    }

    #[test]
    fn sort_with_keys_charges_fuel_only_past_256_code_units() {
        let mut vm = Vm::new();
        let short_sorted = sized_values(&mut vm, 256, 257);
        let mut short_input = short_sorted.clone();
        short_input.reverse();
        let mut elements = ElementsKind::PackedValues(short_input);
        vm.reset_fuel(1);
        assert!(sort_default_lex(&mut elements, &mut vm).expect("256-unit strings need no fuel"));
        assert_eq!(packed_values(&elements), short_sorted.as_slice());

        let long_sorted = sized_values(&mut vm, 257, 257);
        let mut long_input = long_sorted;
        long_input.reverse();
        let mut elements = ElementsKind::PackedValues(long_input.clone());
        vm.reset_fuel(1);
        let error =
            sort_default_lex(&mut elements, &mut vm).expect_err("257-unit strings charge fuel");
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(packed_values(&elements), long_input.as_slice());
    }
}
