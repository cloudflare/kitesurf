// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sparse-array fast paths shared by join, concat, and JSON property-list building.
//! Missing slots are skipped only while the prototype chain has no indexed properties.

use alloc::vec::Vec;

use super::*;
use crate::Heap;
use crate::string::{Text, TextBuilder, invalid_string_length};

/// Checks whether `target` is a plain sparse `Array` whose prototype chain defines no
/// indexed properties, returning its ids when absent slots are guaranteed holes.
pub(crate) fn plain_sparse_elements(vm: &mut Vm, target: Value) -> Option<(ObjectId, ElementsId)> {
    let id = target.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let elements = header.elements?;
    if !matches!(
        vm.heap.elements.get(elements),
        Some(ElementsKind::Sparse(_))
    ) {
        return None;
    }
    // Two calls resolve a cold `Names::Unknown` entry on the first sparse check
    // without changing the prototype index cache fast path.
    let clear = crate::vm::inherits_no_index(vm, header.proto)
        || crate::vm::inherits_no_index(vm, header.proto);
    clear.then_some((id, elements))
}

pub(crate) fn is_sparse_array(heap: &Heap, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return false;
    }
    header.elements.is_some_and(|elements| {
        matches!(heap.elements.get(elements), Some(ElementsKind::Sparse(_)))
    })
}

/// Reports whether `target` is a plain dense `Array` (never sparse, dict, or proxy),
/// so JSON array-length prechecks leave dense arrays untouched.
pub(crate) fn is_dense_array(heap: &Heap, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = heap.header(id);
    header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header
            .elements
            .and_then(|eid| heap.elements.get(eid))
            .is_none_or(|kind| kind.as_dense().is_some())
}

/// Rejects a non-dense JSON array length above half the heap string ceiling
/// because every entry emits at least two characters (`x,` or `[]`).
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn check_json_array_length_heap(heap: &Heap, length: u64) -> R<()> {
    if length > u64::from(heap.strings.max_string_units() / 2) {
        return Err(invalid_string_length());
    }
    Ok(())
}

/// Rejects a non-dense JSON array exceeding half the string ceiling before element
/// access, charging fuel up to that ceiling so tight budgets stop first.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn check_json_array_length(vm: &mut Vm, length: u64) -> R<()> {
    let max_units = vm.heap.strings.max_string_units();
    if length > u64::from(max_units / 2) {
        vm.charge_work(u64::from(max_units))?;
        return Err(invalid_string_length());
    }
    Ok(())
}

pub(crate) fn collect_sparse_keys(
    vm: &mut Vm,
    elements: ElementsId,
    start: u64,
    end: u64,
    per_entry_work: u64,
) -> R<Option<Vec<u32>>> {
    let count = {
        let Some(ElementsKind::Sparse(map)) = vm.heap.elements.get(elements) else {
            return Ok(None);
        };
        map.len() as u64
    };
    vm.charge_work(count.saturating_mul(per_entry_work))?;
    let Some(ElementsKind::Sparse(map)) = vm.heap.elements.get(elements) else {
        return Ok(None);
    };
    let mut keys = Vec::new();
    for (&idx, &val) in map.iter() {
        if u64::from(idx) >= start && u64::from(idx) < end && !val.is_empty() {
            keys.push(idx);
        }
    }
    keys.sort_unstable();
    Ok(Some(keys))
}

/// Rejects array joins whose separator copies alone exceed the string unit limit,
/// charging fuel up to that ceiling so tight budgets stop before RangeError.
#[cold]
#[inline(never)]
pub(super) fn check_join_separator_bound(
    vm: &mut Vm,
    out_len: usize,
    len: u64,
    sep_len: usize,
) -> R<()> {
    if len <= 1 || sep_len == 0 {
        return Ok(());
    }
    let max_units = u64::from(vm.heap.strings.max_string_units());
    let sep_units = u128::from(len - 1).saturating_mul(sep_len as u128);
    if (out_len as u128).saturating_add(sep_units) <= u128::from(max_units) {
        return Ok(());
    }
    vm.charge_work(max_units.saturating_sub(out_len as u64))?;
    Err(invalid_string_length())
}

fn push_repeated_separator(
    vm: &mut Vm,
    separator: Text<'_>,
    count: u64,
    out: &mut TextBuilder,
) -> R<()> {
    if count == 0 || separator.len() == 0 {
        return Ok(());
    }
    let total_units = u128::from(count).saturating_mul(separator.len() as u128);
    let max_units = u64::from(vm.heap.strings.max_string_units());
    if (out.len() as u128).saturating_add(total_units) > u128::from(max_units) {
        vm.charge_work(max_units.saturating_sub(out.len() as u64))?;
        return Err(invalid_string_length());
    }
    vm.charge_work(total_units as u64)?;
    match separator {
        Text::Latin1(&[byte]) => {
            let buf = [byte; 4096];
            let mut remaining = count;
            while remaining > 0 {
                let chunk = remaining.min(4096) as usize;
                out.push_latin1(&buf[..chunk]);
                if out.is_failed() {
                    return Err(invalid_string_length());
                }
                remaining -= chunk as u64;
            }
        }
        Text::Latin1(bytes) if !bytes.is_empty() && bytes.len() <= 2048 => {
            let mut remaining = count;
            let reps = 4096 / bytes.len();
            let chunk_len = reps * bytes.len();
            let mut tile = [0u8; 4096];
            for slot in tile[..chunk_len].chunks_exact_mut(bytes.len()) {
                slot.copy_from_slice(bytes);
            }
            while remaining >= reps as u64 {
                out.push_latin1(&tile[..chunk_len]);
                if out.is_failed() {
                    return Err(invalid_string_length());
                }
                remaining -= reps as u64;
            }
            while remaining > 0 {
                out.push_latin1(bytes);
                if out.is_failed() {
                    return Err(invalid_string_length());
                }
                remaining -= 1;
            }
        }
        _ => {
            for _ in 0..count {
                out.push_text(separator);
                if out.is_failed() {
                    return Err(invalid_string_length());
                }
            }
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
pub(super) fn write_sparse_join(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    start: u64,
    len: u64,
    separator: Text<'_>,
    out: &mut TextBuilder,
) -> R<u64> {
    let Some((_, elements)) = plain_sparse_elements(vm, target) else {
        return Ok(start);
    };
    let Some(keys) = collect_sparse_keys(vm, elements, start, len, ELEMENT_ACCESS_WORK)? else {
        return Ok(start);
    };
    let mut cursor = start;
    for key in keys {
        let k = u64::from(key);
        let seps = if k == 0 { 0 } else { (k + 1) - cursor.max(1) };
        push_repeated_separator(vm, separator, seps, out)?;
        let value = vm
            .heap
            .elements
            .get_elem(elements, key)
            .unwrap_or(Value::UNDEFINED);
        let written = out.len();
        if value.is_nullish() || out.push_primitive(&vm.heap.strings, value) {
            if out.is_failed() {
                return Err(invalid_string_length());
            }
            vm.charge_work((out.len() - written) as u64)?;
            cursor = k + 1;
            continue;
        }
        super::ops::append_join_element(vm, host, value, out)?;
        if out.is_failed() {
            return Err(invalid_string_length());
        }
        vm.charge_work((out.len() - written) as u64)?;
        return Ok(k + 1);
    }
    let trailing = len.saturating_sub(cursor.max(1));
    push_repeated_separator(vm, separator, trailing, out)?;
    Ok(len)
}

fn restore_sparse_map(vm: &mut Vm, dst_id: ElementsId, map: SparseElements) {
    if let Some(mut kind) = vm.heap.elements.get_mut(dst_id)
        && let ElementsKind::Sparse(slot) = &mut *kind
    {
        **slot = map;
    }
}

#[cold]
#[inline(never)]
pub(super) fn append_dense_to_sparse(
    vm: &mut Vm,
    dst_id: ElementsId,
    src_id: ElementsId,
) -> R<bool> {
    let Some(src_len) = vm.heap.elements.get(src_id).map(|kind| kind.len()) else {
        return Ok(false);
    };
    let mut dst_map = {
        let Some(mut kind) = vm.heap.elements.get_mut(dst_id) else {
            return Ok(false);
        };
        let ElementsKind::Sparse(slot) = &mut *kind else {
            return Ok(false);
        };
        core::mem::take(&mut **slot)
    };
    let base = dst_map.length();
    let new_len = u64::from(base) + u64::from(src_len);
    if new_len > u64::from(u32::MAX) {
        restore_sparse_map(vm, dst_id, dst_map);
        return Err(err(ErrorKind::RangeError, "Invalid array length"));
    }
    if let Some(src_kind) = vm.heap.elements.get(src_id) {
        for i in 0..src_len {
            if let Some(val) = src_kind.get(i)
                && !val.is_empty()
            {
                dst_map.insert(base + i, val);
            }
        }
    }
    dst_map.set_length(new_len as u32);
    restore_sparse_map(vm, dst_id, dst_map);
    Ok(true)
}

#[cold]
#[inline(never)]
pub(super) fn copy_sparse_into_sparse(
    vm: &mut Vm,
    dst_id: ElementsId,
    src_id: ElementsId,
    offset: u32,
    len: u64,
    final_len: u32,
) -> R<()> {
    let mut dst_map = {
        let Some(mut kind) = vm.heap.elements.get_mut(dst_id) else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list lost its elements",
            ));
        };
        let ElementsKind::Sparse(slot) = &mut *kind else {
            return Err(err(
                ErrorKind::InternalError,
                "rooted list changed its elements",
            ));
        };
        core::mem::take(&mut **slot)
    };
    dst_map.set_length(final_len);
    if let Some(ElementsKind::Sparse(src_map)) = vm.heap.elements.get(src_id) {
        for (&idx, &val) in src_map.iter() {
            if u64::from(idx) < len && !val.is_empty() {
                dst_map.insert(offset + idx, val);
            }
        }
    }
    restore_sparse_map(vm, dst_id, dst_map);
    Ok(())
}

#[cold]
#[inline(never)]
pub(super) fn concat_sparse_species(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    len: u64,
    result: Value,
    next: &mut u64,
) -> R<bool> {
    let Some(rid) = result.as_object() else {
        return Ok(false);
    };
    let header = vm.heap.header(rid);
    if header.kind == ObjectKind::Proxy
        || header.kind == ObjectKind::Host
        || header.shape == ShapeId::PROXY
    {
        return Ok(false);
    }
    let Some((_, elements)) = plain_sparse_elements(vm, item) else {
        return Ok(false);
    };
    let work = 2 * ELEMENT_ACCESS_WORK;
    let Some(keys) = collect_sparse_keys(vm, elements, 0, len, work)? else {
        return Ok(false);
    };
    for key in keys {
        let Some(val) = vm
            .heap
            .elements
            .get_elem(elements, key)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let roots = vm.heap.roots.len();
        vm.root_temp(val);
        super::generic::create_data_property_or_throw(
            vm,
            host,
            result,
            *next + u64::from(key),
            val,
        )?;
        vm.heap.roots.truncate(roots);
    }
    *next = next
        .checked_add(len)
        .ok_or_else(|| err(ErrorKind::TypeError, "Invalid array length"))?;
    Ok(true)
}
#[inline]
pub(super) fn append_dense_kind(kind: &ElementsKind, out: &mut Vec<Value>) -> bool {
    match kind {
        ElementsKind::PackedValues(data) => out.extend_from_slice(data),
        ElementsKind::PackedI32(data) => {
            out.extend(data.iter().map(|&value| Value::from_i32(value)));
        }
        ElementsKind::PackedF64(data) => {
            out.extend(data.iter().map(|&value| Value::from_f64(value)));
        }
        ElementsKind::InlineI32 { len, data } => {
            let items = ElementsKind::inline_i32_slice(*len, data);
            out.extend(items.iter().map(|&value| Value::from_i32(value)));
        }
        ElementsKind::InlineValue(value) if !value.is_empty() => out.push(*value),
        _ => return false,
    }
    true
}

/// Identifies a hole-free dense array matching `len` and whether any element is GC-managed,
/// so `RootedList` checks the source once and stays local for non-GC values.
pub(super) fn dense_concat_info(vm: &Vm, item: Value, len: u64) -> Option<(ElementsId, bool)> {
    let id = item.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let elements = header.elements?;
    let kind = vm.heap.elements.get(elements)?;
    if u64::from(kind.len()) != len {
        return None;
    }
    let has_gc = match kind {
        ElementsKind::PackedValues(data) => {
            let mut gc = false;
            for &val in data {
                if val.is_empty() {
                    return None;
                }
                gc |= val.is_gc_managed();
            }
            gc
        }
        ElementsKind::InlineValue(val) => {
            if val.is_empty() {
                return None;
            }
            val.is_gc_managed()
        }
        ElementsKind::Sparse(_) | ElementsKind::Empty => return None,
        ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. } => false,
    };
    Some((elements, has_gc))
}

pub(super) fn sparse_from_values(len: u32, values: Vec<Value>) -> SparseElements {
    let mut map = SparseElements::with_len(len);
    for (index, value) in values.into_iter().enumerate() {
        if !value.is_empty() {
            map.insert(index as u32, value);
        }
    }
    map
}
