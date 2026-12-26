// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sort keys for the default lexicographic sort: what each element compares as, and how two
//! keys are ordered while charging the fuel that long string comparisons cost.

use core::cmp::Ordering;

use crate::error::{ErrorKind, JsError};
use crate::string::StringArena;
use crate::value::{StringId, Value};
use crate::vm::Vm;
use crate::vm::ops::string_compare_work;

use super::{StrView, compare_views, str_cmp, string_view};

pub(super) enum SortKey {
    /// A flattened string handle next to the code unit count its comparisons charge for.
    Str(StringId, u32),
    Owned(String),
    Undefined,
    Hole,
}

impl SortKey {
    fn rank(&self) -> u8 {
        match self {
            Self::Str(..) | Self::Owned(_) => 0,
            Self::Undefined => 1,
            Self::Hole => 2,
        }
    }
}

/// Non-generic sort core so callers share one `sort_unstable_by` instantiation.
#[inline(never)]
fn sort_indices_stable_dyn(
    len: usize,
    cmp: &mut dyn FnMut(usize, usize) -> Ordering,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    order.sort_unstable_by(|&left, &right| cmp(left, right).then_with(|| left.cmp(&right)));
    order
}

/// Returns `0..len` ordered by `cmp`, ties broken by the original index so the unstable
/// sort matches a stable one.
#[inline]
pub(crate) fn sort_indices_stable<F: FnMut(usize, usize) -> Ordering>(
    len: usize,
    mut cmp: F,
) -> Vec<usize> {
    sort_indices_stable_dyn(len, &mut cmp)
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

pub(super) fn sort_with_keys<T: Copy>(
    values: &mut [T],
    keys: &[SortKey],
    vm: &mut Vm,
) -> Result<(), JsError> {
    let order = match short_string_order(keys, vm) {
        Some(order) => order,
        None => {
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
            order
        }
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
        match (left, right) {
            (SortKey::Str(a, la), SortKey::Str(b, lb)) => {
                if a == b {
                    return Ok(Ordering::Equal);
                }
                string_compare_work(*la, *lb)
            }
            (SortKey::Str(_, la), SortKey::Owned(b)) => string_compare_work(*la, owned_len(b)),
            (SortKey::Owned(a), SortKey::Str(_, lb)) => string_compare_work(owned_len(a), *lb),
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
        (SortKey::Str(a, _), SortKey::Str(b, _)) => str_cmp(strings, *a, *b),
        (SortKey::Str(a, _), SortKey::Owned(b)) => compare_str_owned(strings, *a, b),
        (SortKey::Owned(a), SortKey::Str(b, _)) => compare_str_owned(strings, *b, a).reverse(),
        (SortKey::Owned(a), SortKey::Owned(b)) => a.as_bytes().cmp(b.as_bytes()),
        _ => Ordering::Equal,
    })
}

pub(super) fn lex_key(value: Value, vm: &mut Vm) -> Result<Option<SortKey>, JsError> {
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
            .is_some_and(|data| data.has_children());
        if pending {
            let len = vm.heap.strings.len(id);
            vm.charge_work(u64::from(len).max(1))?;
        }
        vm.heap.strings.flatten(id);
        let len = string_len(&vm.heap.strings, id);
        return Ok(Some(SortKey::Str(id, len)));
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
