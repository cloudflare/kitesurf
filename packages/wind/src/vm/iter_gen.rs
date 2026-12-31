// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator parameter-prologue execution, spread flattening, and array builders.

use core::ops::Range;
use alloc::vec::Vec;
use smallvec::SmallVec;
use super::*;
use crate::builtins::array_ops::{kind_from_exact_iter, kind_from_values, kind_from_values_owned};
use crate::builtins::collections::{self, weak};
use crate::error::{JsError, Span};
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, Opcode, Prologue, SpanTable, decode_bx, encode_abx,
};
use crate::shape::PropertyFlags;

pub(super) const PROLOGUE_CHUNK_FLAG: u16 = 1 << 15;

pub(crate) fn collect_window_values(vm: &Vm, base: usize, start: u8, count: u8) -> Vec<Value> {
    let mut values = Vec::with_capacity(usize::from(count));
    for offset in 0..usize::from(count) {
        let index = usize::from(start).saturating_add(offset);
        let value = vm
            .regs
            .get(base + index)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        values.push(value);
    }
    values
}

const DENSE_SPREAD_CHUNK: u64 = 1024;
const DIRECT_FAST_MAX_LEN: usize = (DENSE_SPREAD_CHUNK - 1) as usize;

fn range_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid array length")
}

/// Reserves room for `added` values, failing as an array that is too long would.
pub(super) fn reserve_spread(out: &mut Vec<Value>, added: usize) -> Result<(), JsError> {
    let Some(total) = out.len().checked_add(added) else {
        return Err(range_error());
    };
    if total > u32::MAX as usize {
        return Err(range_error());
    }
    out.try_reserve(added).map_err(|_| range_error())
}

/// Dense elements are copied in bulk, so charge one step per 1024 of them and keep small
/// spreads free.
pub(crate) fn charge_dense_spread(vm: &mut Vm, len: usize) -> Result<(), JsError> {
    let chunks = len as u64 / DENSE_SPREAD_CHUNK;
    if chunks > 0 {
        vm.charge_work(chunks * crate::vm::NATIVE_WORK_PER_STEP)?;
    }
    Ok(())
}

pub(super) fn push_rooted(vm: &mut Vm, out: &mut Vec<Value>, value: Value) {
    if value.is_gc_managed() {
        vm.root_temp(value);
    }
    out.push(value);
}

fn flatten_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    // A hole can have an inherited getter, which can change the length.
    let mut index = 0u32;
    while index < property::array_length(vm, id) {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        let item = property::get_element(vm, host, value, Value::from_number(f64::from(index)))?;
        push_rooted(vm, out, item);
        index += 1;
    }
    Ok(())
}

fn flatten_string(vm: &mut Vm, id: StringId, out: &mut Vec<Value>) -> Result<(), JsError> {
    if vm.heap.strings.is_ascii(id)
        && let Some(crate::string::Text::Latin1(bytes)) = vm.heap.strings.text(id)
    {
        let len = bytes.len();
        let work = u64::try_from(len)
            .unwrap_or(u64::MAX)
            .saturating_mul(crate::vm::NATIVE_WORK_PER_STEP);
        vm.charge_work(work)?;
        reserve_spread(out, len)?;
        if let Some(crate::string::Text::Latin1(bytes)) = vm.heap.strings.text(id) {
            out.extend(
                bytes
                    .iter()
                    .map(|&b| Value::from_string(crate::value::StringId(u32::from(b) + 1))),
            );
        }
        return Ok(());
    }
    let mut cursor = 0;
    while let Some((piece, next_cursor)) = vm.heap.strings.next_code_point(id, cursor) {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        push_rooted(vm, out, Value::from_string(piece));
        cursor = next_cursor;
    }
    Ok(())
}

#[rustfmt::skip]
fn flatten_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    vm.root_temp(iterator); vm.root_temp(next);
    let generator = resume::original(vm, iterator, next);
    let start = out.len();
    if generator.is_none() && crate::vm::collect_js_iterator(vm, host, iterator, next, out)? {
        // `collect_js_iterator` may pop its own root frame on return, so root appended values
        // into the caller's frame before a later spread part allocates.
        root_appended(vm, out, start, true);
        return Ok(());
    }
    loop {
        if let Some(generator) = generator
            && resume::collect(vm, host, generator, out)?
        {
            return Ok(());
        }
        let item = match builtin::advance_builtin(vm, host, iterator, next)? {
            Some(item) => item,
            None => {
                let (item, done) = protocol_step(vm, host, iterator, next)?;
                (!done).then_some(item)
            }
        };
        let Some(item) = item else { return Ok(()); };
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        push_rooted(vm, out, item);
    }
}

static EMPTY_ELEMENTS: ElementsKind = ElementsKind::Empty;

/// The elements of a plain array that has them all. A missing one may be inherited, and an
/// array without a shape can have some of them as properties.
fn complete_elements(vm: &mut Vm, id: ObjectId) -> Option<&ElementsKind> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT || !builtin::is_plain_array_header(vm, id, header) {
        return None;
    }
    let Some(elements) = vm.heap.elements_of(id) else {
        return Some(&EMPTY_ELEMENTS);
    };
    let kind = vm.heap.elements.get(elements)?;
    match kind {
        ElementsKind::Sparse(_) => None,
        _ if kind.len() > i32::MAX as u32 => None,
        ElementsKind::PackedValues(data) if data.iter().any(|item| item.is_empty()) => None,
        _ => Some(kind),
    }
}

/// The items of an array that iterates as it did before any page script ran, or `None` when
/// reading the items could run page code.
pub fn plain_array_items(vm: &mut Vm, value: Value) -> Option<Vec<Value>> {
    let mut items = Vec::new();
    complete_elements(vm, value.as_object()?)?.append_to(&mut items);
    Some(items)
}

fn flatten_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &[Value],
) -> Result<Vec<Value>, JsError> {
    let base = vm.enter_roots();
    for &value in values {
        vm.root_temp(value);
    }
    let outcome = flatten_values_inner(vm, host, values);
    vm.exit_roots(base);
    outcome
}

/// Whether nothing has changed how `id` iterates as a `Set`.
/// Requires untouched `Set.prototype[Symbol.iterator]`, `SetIterator.next`, and no `return`.
pub(crate) fn is_plain_set(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Set
        && header.proto == vm.intrinsics.set_proto
        && (header.shape == ShapeId::EMPTY
            || crate::builtins::object::own_entry(vm, id, iterator_atom()).is_none())
        && builtin::set_is_intact(vm)
}

/// Roots what a source appended from `start`, for a later source that may remove the
/// array or table they came from.
fn root_appended(vm: &mut Vm, out: &[Value], start: usize, root_items: bool) {
    for &item in out[start..].iter().filter(|_| root_items) {
        if item.is_gc_managed() {
            vm.root_temp(item);
        }
    }
}

fn flatten_plain_set(
    vm: &mut Vm,
    id: ObjectId,
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    let payload = vm.heap.header(id).payload as u32;
    let Some(table) = vm.heap.sets.get_raw(payload) else {
        return Ok(());
    };
    let added = table.len();
    if added == 0 {
        return Ok(());
    }
    let start = out.len();
    reserve_spread(out, added)?;
    let entries = table.entries();
    if added == entries.len() {
        out.extend_from_slice(entries);
    } else {
        out.extend(entries.iter().copied().filter(|value| !value.is_empty()));
    }
    charge_dense_spread(vm, added)?;
    root_appended(vm, out, start, root_items);
    Ok(())
}

/// Whether nothing has changed how `id` iterates as a `Map`: the checks a plain `Set` gets.
pub(crate) fn is_plain_map(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Map
        && header.proto == vm.intrinsics.map_proto
        && (header.shape == ShapeId::EMPTY
            || crate::builtins::object::own_entry(vm, id, iterator_atom()).is_none())
        && builtin::map_is_intact(vm)
}

/// The map, entry kind and position of a `Map` iterator that no page has changed.
#[rustfmt::skip]
fn plain_map_iterator(vm: &mut Vm, id: ObjectId) -> Option<(ObjectId, u32, Option<u64>)> {
    let header = vm.heap.header(id);
    let kind = header.aux_u32;
    if header.kind != ObjectKind::Ordinary
        || Some(header.shape) != vm.intrinsics.collection_iterator_shape
        || header.proto != vm.intrinsics.map_iterator.proto
        || !(weak::MAP_KEYS..=weak::MAP_ENTRIES).contains(&kind)
        || !builtin::map_iter_self_intact(vm)
    {
        return None;
    }
    let target = vm.heap.inline_value(id, 0).as_object()?;
    let position = vm.heap.inline_value(id, 1).as_f64().map(|p| p as u64);
    (vm.heap.kind_of(target) == ObjectKind::Map).then_some((target, kind, position))
}

/// Appends what the rest of a plain `Map`, or a plain `Map` iterator, yields. Returns `false`
/// when `id` is neither, leaving `out` as it was.
#[rustfmt::skip]
fn flatten_plain_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    let (iterator, target, kind, start) = match plain_map_iterator(vm, id) {
        Some((target, kind, position)) => (Some(id), target, kind, position),
        None if is_plain_map(vm, id) => (None, id, weak::MAP_ENTRIES, Some(0)),
        None => return Ok(false),
    };
    let Some(mut cursor) = start else { return Ok(true); };
    let mut pairs: SmallVec<[(Value, Value); 8]> = SmallVec::new();
    let payload = vm.heap.header(target).payload as u32;
    if let Some(table) = vm.heap.maps.get_raw(payload) {
        pairs.extend(core::iter::from_fn(|| table.next_live(&mut cursor)));
    }
    if pairs.len() >= LARGE_SPREAD_ELEMENTS as usize {
        vm.safe_point(host);
        let still_plain = match iterator {
            Some(id) => plain_map_iterator(vm, id) == Some((target, kind, start)),
            None => is_plain_map(vm, target),
        };
        if !still_plain { return Ok(false); }
    }
    if let Some(id) = iterator { vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED); }
    let added = pairs.len();
    if added == 0 { return Ok(true); }
    reserve_spread(out, added)?;
    charge_dense_spread(vm, added)?;
    let fresh = kind == weak::MAP_ENTRIES;
    for (key, value) in pairs {
        let item = if fresh { builtin::pair_array(vm, key, value) }
            else if kind == weak::MAP_KEYS { key } else { value };
        if fresh || root_items { push_rooted(vm, out, item); } else { out.push(item); }
    }
    Ok(true)
}

#[rustfmt::skip]
pub(crate) fn plain_set_iterator(vm: &mut Vm, id: ObjectId) -> Option<(ObjectId, u32, Option<u64>)> {
    let header = vm.heap.header(id);
    let kind = header.aux_u32;
    if header.kind != ObjectKind::Ordinary
        || Some(header.shape) != vm.intrinsics.collection_iterator_shape
        || header.proto != vm.intrinsics.set_iterator.proto
        || !(weak::SET_VALUES..=weak::SET_ENTRIES).contains(&kind)
        || !builtin::set_iter_self_intact(vm)
    {
        return None;
    }
    let target = vm.heap.inline_value(id, 0).as_object()?;
    let position = vm.heap.inline_value(id, 1).as_f64().map(|p| p as u64);
    (vm.heap.kind_of(target) == ObjectKind::Set).then_some((target, kind, position))
}

#[rustfmt::skip]
fn flatten_plain_set_iter(
    vm: &mut Vm,
    id: ObjectId,
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    let Some((target, kind, position)) = plain_set_iterator(vm, id) else { return Ok(false) };
    let Some(mut cursor) = position else { return Ok(true) };
    if kind == weak::SET_VALUES && cursor == 0 {
        flatten_plain_set(vm, target, root_items, out)?;
        vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
        return Ok(true);
    }
    let mut items: SmallVec<[Value; 8]> = SmallVec::new();
    let payload = vm.heap.header(target).payload as u32;
    if let Some(table) = vm.heap.sets.get_raw(payload) {
        items.extend(core::iter::from_fn(|| table.next_live(&mut cursor)));
    }
    let fresh = kind == weak::SET_ENTRIES;
    if fresh && items.len() >= LARGE_SPREAD_ELEMENTS as usize { return Ok(false); }
    vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
    let added = items.len();
    if added == 0 { return Ok(true); }
    reserve_spread(out, added)?;
    charge_dense_spread(vm, added)?;
    for value in items {
        let item = if fresh { builtin::pair_array(vm, value, value) } else { value };
        if fresh || root_items { push_rooted(vm, out, item); } else { out.push(item); }
    }
    Ok(true)
}

/// The target, kind and position of an array iterator that no page has changed.
fn plain_array_iterator(vm: &mut Vm, id: ObjectId) -> Option<(ObjectId, i32, i32)> {
    let header = vm.heap.header(id);
    let plain = Some(header.shape) == vm.intrinsics.array_iterator_shape
        && header.proto == vm.intrinsics.array_iterator.proto
        && builtin::array_iter_self_intact(vm);
    if !plain {
        return None;
    }
    let target = vm.heap.inline_value(id, 0).as_object()?;
    let index = vm.heap.inline_value(id, 1).as_i32()?;
    let kind = vm.heap.inline_value(id, 2).as_i32()?;
    Some((target, kind, index))
}

/// The length of what an array iterator may still yield from `target`, when every index holds
/// a dense element: a plain array, a typed array, or an array-like object such as `arguments`.
fn iterator_target_len(vm: &mut Vm, target: ObjectId) -> Option<u32> {
    if complete_elements(vm, target).is_some() {
        return Some(crate::builtins::array_len(vm, target));
    }
    if let Some(len) = plain_typed_len(vm, target) {
        return Some(len);
    }
    builtin::plain_array_like_len(vm, target)
}

/// The length of a typed array that still iterates the built-in way, when it can be read.
pub(super) fn plain_typed_len(vm: &mut Vm, target: ObjectId) -> Option<u32> {
    if !builtin::plain_typed_array(vm, target) {
        return None;
    }
    let value = Value::from_object(target);
    let len = crate::builtins::typed_array::view::iteration_length(vm, value);
    let len = u32::try_from(len.ok().flatten()?).ok()?;
    let readable = len == 0 || property::typed_array_get(vm, target, 0).is_some();
    readable.then_some(len)
}

/// Appends what an untouched array iterator still yields and leaves it at its end.
fn flatten_array_iterator(
    vm: &mut Vm,
    id: ObjectId,
    target: ObjectId,
    kind: i32,
    index: i32,
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    let Some(len) = iterator_target_len(vm, target) else {
        return Ok(false);
    };
    let first = (index.max(0) as u32).min(len) as usize;
    let added = len as usize - first;
    if kind == 2 && added >= LARGE_SPREAD_ELEMENTS as usize {
        return Ok(false);
    }
    reserve_spread(out, added)?;
    charge_dense_spread(vm, added)?;
    if kind == 0 {
        out.extend((first..len as usize).map(|i| Value::from_u32(i as u32)));
    } else {
        for i in first..len as usize {
            let item = if vm.heap.kind_of(target) == ObjectKind::TypedArray {
                property::typed_array_get(vm, target, i as u32).unwrap_or(Value::UNDEFINED)
            } else {
                vm.heap
                    .elements_of(target)
                    .and_then(|e| vm.heap.elements.get_elem(e, i as u32))
                    .unwrap_or(Value::UNDEFINED)
            };
            let value = match kind {
                1 => item,
                _ => builtin::pair_array(vm, Value::from_u32(i as u32), item),
            };
            if kind == 2 || root_items || value.is_gc_managed() {
                push_rooted(vm, out, value);
            } else {
                out.push(value);
            }
        }
    }
    // An exhausted array iterator drops its target, so growing the array later cannot resume it.
    vm.heap.set_inline_primitive(id, 0, Value::UNDEFINED);
    vm.heap
        .set_inline_primitive(id, 1, Value::from_i32(len as i32));
    Ok(true)
}

/// Appends what `source` yields as a built-in iterable whose protocol no page has changed.
/// Returns `false` for anything else, leaving `out` as it was.
fn flatten_plain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    if let Some(id) = source.as_string() {
        if !collections::string_fast_path_ok(vm) {
            return Ok(false);
        }
        vm.heap.strings.flatten(id);
        flatten_string(vm, id, out)?;
        return Ok(true);
    }
    let Some(id) = source.as_object() else {
        return Ok(false);
    };
    match vm.heap.header(id).kind {
        ObjectKind::Array => {
            if let Some(kind) = complete_elements(vm, id) {
                let added = kind.len() as usize;
                let start = out.len();
                reserve_spread(out, added)?;
                kind.append_to(out);
                charge_dense_spread(vm, added)?;
                root_appended(vm, out, start, root_items);
                return Ok(true);
            }
            if !builtin::is_plain_array(vm, id) {
                return Ok(false);
            }
            flatten_array(vm, host, source, id, out)?;
            Ok(true)
        }
        ObjectKind::Set => {
            if !is_plain_set(vm, id) {
                return Ok(false);
            }
            flatten_plain_set(vm, id, root_items, out)?;
            Ok(true)
        }
        ObjectKind::Map => flatten_plain_map(vm, host, id, root_items, out),
        ObjectKind::TypedArray => crate::vm::iter::seq::flatten_plain_typed(vm, id, out),
        ObjectKind::Ordinary => {
            if let Some((target, kind, index)) = plain_array_iterator(vm, id) {
                return flatten_array_iterator(vm, id, target, kind, index, root_items, out);
            }
            if flatten_plain_map(vm, host, id, root_items, out)?
                || flatten_plain_set_iter(vm, id, root_items, out)?
                || crate::builtins::regexp::flatten_match_all_iter(vm, host, id, out)?
            {
                return Ok(true);
            }
            let Some(len) = builtin::plain_array_like_len(vm, id) else {
                return Ok(false);
            };
            let Some(elements) = vm.heap.elements_of(id) else {
                return Ok(false);
            };
            let start = out.len();
            reserve_spread(out, len as usize)?;
            charge_dense_spread(vm, len as usize)?;
            for i in 0..len {
                let item = vm
                    .heap
                    .elements
                    .get_elem(elements, i)
                    .unwrap_or(Value::UNDEFINED);
                out.push(item);
            }
            root_appended(vm, out, start, root_items);
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[inline(never)]
fn copy_dense_elements(vm: &mut Vm, id: ObjectId, max_len: usize) -> Option<Value> {
    let Some(eid) = vm.heap.elements_of(id) else {
        return Some(new_array(vm, ElementsKind::Empty));
    };
    let cloned = {
        let kind = vm.heap.elements.get(eid)?;
        if matches!(kind, ElementsKind::Sparse(_)) || kind.len() as usize > max_len {
            return None;
        }
        if let ElementsKind::PackedValues(data) = kind
            && data.iter().any(|value| value.is_empty())
        {
            return None;
        }
        kind.clone()
    };
    Some(new_array(vm, cloned))
}

#[inline(never)]
fn copy_set_table(vm: &mut Vm, payload: u32, max_len: usize) -> Option<Value> {
    let kind = if payload == 0 {
        ElementsKind::Empty
    } else {
        let Some(table) = vm.heap.sets.get_raw(payload) else {
            return Some(new_array(vm, ElementsKind::Empty));
        };
        if table.is_empty() {
            ElementsKind::Empty
        } else {
            let live = table.len();
            let entries = table.entries();
            if live > max_len || entries.len() > max_len {
                return None;
            }
            if live == entries.len() {
                kind_from_values(entries)
            } else {
                kind_from_exact_iter(
                    live,
                    entries.iter().copied().filter(|value| !value.is_empty()),
                )
            }
        }
    };
    Some(new_array(vm, kind))
}

#[inline(never)]
fn copy_map_column_table(
    vm: &mut Vm,
    payload: u32,
    is_keys: bool,
    max_len: usize,
) -> Option<Value> {
    let kind = if payload == 0 {
        ElementsKind::Empty
    } else {
        let Some(table) = vm.heap.maps.get_raw(payload) else {
            return Some(new_array(vm, ElementsKind::Empty));
        };
        if table.is_empty() {
            ElementsKind::Empty
        } else {
            let live = table.len();
            let entries = table.entries();
            if live > max_len || entries.len() > max_len {
                return None;
            }
            if live == entries.len() {
                kind_from_exact_iter(
                    live,
                    entries
                        .iter()
                        .map(|&(key, value)| if is_keys { key } else { value }),
                )
            } else {
                kind_from_exact_iter(
                    live,
                    entries
                        .iter()
                        .copied()
                        .filter(|&(key, _)| !key.is_empty())
                        .map(|(key, value)| if is_keys { key } else { value }),
                )
            }
        }
    };
    Some(new_array(vm, kind))
}

#[inline(never)]
fn copy_map_entries_table(
    vm: &mut Vm,
    target: ObjectId,
    payload: u32,
    max_len: usize,
) -> Option<Value> {
    let (live, entries_len) = match vm.heap.maps.get_raw(payload) {
        None => (0, 0),
        Some(table) if payload == 0 || table.is_empty() => (0, 0),
        Some(table) => {
            let live = table.len();
            let entries_len = table.entries().len();
            if live > max_len || entries_len > max_len {
                return None;
            }
            (live, entries_len)
        }
    };
    if payload == 0 || live == 0 {
        return Some(new_array(vm, ElementsKind::Empty));
    }
    #[cfg(not(feature = "gc_zeal"))]
    let _ = target;
    #[cfg(feature = "gc_zeal")]
    let base = vm.enter_roots();
    #[cfg(feature = "gc_zeal")]
    vm.root_temp(Value::from_object(target));
    let kind = if live == 1 {
        let mut single = Value::UNDEFINED;
        for idx in 0..entries_len {
            let entry = vm
                .heap
                .maps
                .get_raw(payload)
                .and_then(|table| table.entries().get(idx).copied());
            if let Some((key, value)) = entry
                && !key.is_empty()
            {
                single = builtin::pair_array(vm, key, value);
                #[cfg(feature = "gc_zeal")]
                vm.root_temp(single);
                break;
            }
        }
        ElementsKind::InlineValue(single)
    } else {
        let mut pairs = Vec::with_capacity(live);
        for idx in 0..entries_len {
            let entry = vm
                .heap
                .maps
                .get_raw(payload)
                .and_then(|table| table.entries().get(idx).copied());
            let Some((key, value)) = entry else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            let pair = builtin::pair_array(vm, key, value);
            #[cfg(feature = "gc_zeal")]
            vm.root_temp(pair);
            pairs.push(pair);
        }
        ElementsKind::PackedValues(pairs)
    };
    let array = new_array(vm, kind);
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(base);
    Some(array)
}

#[inline(never)]
fn copy_ascii_string(vm: &mut Vm, str_id: StringId, max_len: usize) -> Option<Value> {
    if !builtin::string_is_intact(vm) || !vm.heap.strings.is_ascii(str_id) {
        return None;
    }
    let len = match vm.heap.strings.text(str_id) {
        Some(crate::string::Text::Latin1(bytes)) => bytes.len(),
        _ => return None,
    };
    if len > max_len {
        return None;
    }
    if vm.fuel != u64::MAX && len > 0 {
        let steps = len as u64;
        if vm.fuel <= steps {
            return None;
        }
        vm.fuel -= steps;
    }
    let kind = if len == 0 {
        ElementsKind::Empty
    } else {
        let Some(crate::string::Text::Latin1(bytes)) = vm.heap.strings.text(str_id) else {
            return None;
        };
        if len == 1 {
            ElementsKind::InlineValue(Value::from_string(StringId(u32::from(bytes[0]) + 1)))
        } else {
            let values: Vec<Value> = bytes
                .iter()
                .map(|&byte| Value::from_string(StringId(u32::from(byte) + 1)))
                .collect();
            ElementsKind::PackedValues(values)
        }
    };
    Some(new_array(vm, kind))
}

fn array_keys_kind(len: usize) -> ElementsKind {
    if len == 0 {
        return ElementsKind::Empty;
    }
    if len <= 3 {
        let mut data = [0i32; 3];
        for (index, slot) in data.iter_mut().enumerate().take(len) {
            *slot = index as i32;
        }
        return ElementsKind::InlineI32 {
            len: len as u8,
            data,
        };
    }
    let mut values = Vec::with_capacity(len);
    values.extend(0..len as i32);
    ElementsKind::PackedI32(values)
}

#[inline(never)]
fn copy_array_entries(vm: &mut Vm, id: ObjectId, target: ObjectId, len: usize) -> Option<Value> {
    if len == 0 {
        return Some(new_array(vm, ElementsKind::Empty));
    }
    let eid = vm.heap.elements_of(target)?;
    if let Some(crate::heap::DenseView::Values(data)) =
        vm.heap.elements.get(eid).and_then(ElementsKind::as_dense)
        && data.iter().any(|value| value.is_empty())
    {
        return None;
    }
    #[cfg(not(feature = "gc_zeal"))]
    let _ = (id, target);
    #[cfg(feature = "gc_zeal")]
    let base = vm.enter_roots();
    #[cfg(feature = "gc_zeal")]
    {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(Value::from_object(target));
    }
    let kind = if len == 1 {
        let elem = vm
            .heap
            .elements
            .get_elem(eid, 0)
            .unwrap_or(Value::UNDEFINED);
        let pair = builtin::pair_array(vm, Value::from_i32(0), elem);
        #[cfg(feature = "gc_zeal")]
        vm.root_temp(pair);
        ElementsKind::InlineValue(pair)
    } else {
        let mut pairs = Vec::with_capacity(len);
        for idx in 0..len {
            let elem = vm
                .heap
                .elements
                .get_elem(eid, idx as u32)
                .unwrap_or(Value::UNDEFINED);
            let pair = builtin::pair_array(vm, Value::from_i32(idx as i32), elem);
            #[cfg(feature = "gc_zeal")]
            vm.root_temp(pair);
            pairs.push(pair);
        }
        ElementsKind::PackedValues(pairs)
    };
    let array = new_array(vm, kind);
    #[cfg(feature = "gc_zeal")]
    vm.exit_roots(base);
    Some(array)
}

#[inline(never)]
fn copy_array_iterator(
    vm: &mut Vm,
    id: ObjectId,
    proto: Option<ObjectId>,
    max_len: usize,
) -> Option<Value> {
    if proto != vm.intrinsics.array_iterator.proto || !builtin::array_iter_self_intact(vm) {
        return None;
    }
    let target_value = vm.heap.inline_value(id, 0);
    if target_value.is_undefined() {
        return Some(new_array(vm, ElementsKind::Empty));
    }
    let target = target_value.as_object()?;
    let index = vm.heap.inline_value(id, 1).as_i32()?;
    let kind = vm.heap.inline_value(id, 2).as_i32()?;
    if index != 0 || !(0..=2).contains(&kind) {
        return None;
    }
    let target_header = vm.heap.header(target);
    if target_header.kind != ObjectKind::Array
        || target_header.shape != ShapeId::DENSE_ARRAY
        || target_header.proto != vm.intrinsics.array_proto
    {
        return None;
    }
    let len = match vm.heap.elements_of(target) {
        None => 0,
        Some(eid) => {
            let kind_ref = vm.heap.elements.get(eid)?;
            let dense = kind_ref.as_dense()?;
            dense.len()
        }
    };
    if len > max_len {
        return None;
    }
    let array = match kind {
        0 => new_array(vm, array_keys_kind(len)),
        1 => copy_dense_elements(vm, target, max_len)?,
        2 => copy_array_entries(vm, id, target, len)?,
        _ => return None,
    };
    vm.heap.set_inline_primitive(id, 0, Value::UNDEFINED);
    vm.heap
        .set_inline_primitive(id, 1, Value::from_i32(len as i32));
    Some(array)
}

#[inline(never)]
fn copy_sloppy_arguments(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    max_len: usize,
) -> Option<Value> {
    if header.inline_cap >= 3
        && header.proto == vm.intrinsics.object_proto
        && vm.heap.inline_value(id, 2).as_object() == vm.intrinsics.array_values
        && builtin::is_intact(vm)
    {
        let len = vm.heap.inline_value(id, 0).as_i32().filter(|&n| n >= 0)? as usize;
        if len > max_len {
            return None;
        }
        let actual = vm
            .heap
            .elements_of(id)
            .map_or(0, |eid| vm.heap.elements.len(eid) as usize);
        if actual != len {
            return None;
        }
        return copy_dense_elements(vm, id, max_len);
    }
    None
}

fn try_collect_direct(vm: &mut Vm, source: Value, max_len: usize) -> Option<Value> {
    if let Some(str_id) = source.as_string() {
        return copy_ascii_string(vm, str_id, max_len);
    }
    let id = source.as_object()?;
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Array => {
            if header.shape == ShapeId::DENSE_ARRAY
                && header.proto == vm.intrinsics.array_proto
                && builtin::is_intact(vm)
            {
                return copy_dense_elements(vm, id, max_len);
            }
            None
        }
        ObjectKind::Set => {
            if header.shape == ShapeId::EMPTY
                && header.proto == vm.intrinsics.set_proto
                && builtin::set_is_intact(vm)
            {
                return copy_set_table(vm, header.payload as u32, max_len);
            }
            None
        }
        ObjectKind::Map => {
            if header.shape == ShapeId::EMPTY
                && header.proto == vm.intrinsics.map_proto
                && builtin::map_is_intact(vm)
            {
                return copy_map_entries_table(vm, id, header.payload as u32, max_len);
            }
            None
        }
        ObjectKind::TypedArray => crate::vm::iter::seq::copy_plain_typed(vm, header, max_len),
        ObjectKind::Ordinary => {
            if Some(header.shape) == vm.intrinsics.collection_iterator_shape {
                if let Some((target, kind, position)) = plain_map_iterator(vm, id) {
                    let Some(pos) = position else {
                        return Some(new_array(vm, ElementsKind::Empty));
                    };
                    if pos != 0 {
                        return None;
                    }
                    let payload = vm.heap.header(target).payload as u32;
                    let array = match kind {
                        weak::MAP_KEYS => copy_map_column_table(vm, payload, true, max_len)?,
                        weak::MAP_VALUES => copy_map_column_table(vm, payload, false, max_len)?,
                        weak::MAP_ENTRIES => copy_map_entries_table(vm, target, payload, max_len)?,
                        _ => return None,
                    };
                    vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
                    return Some(array);
                }
                if let Some((target, kind, position)) = plain_set_iterator(vm, id) {
                    let Some(pos) = position else {
                        return Some(new_array(vm, ElementsKind::Empty));
                    };
                    if kind == weak::SET_VALUES && pos == 0 {
                        let payload = vm.heap.header(target).payload as u32;
                        let array = copy_set_table(vm, payload, max_len)?;
                        vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
                        return Some(array);
                    }
                }
                return None;
            }
            if Some(header.shape) == vm.intrinsics.array_iterator_shape {
                return copy_array_iterator(vm, id, header.proto, max_len);
            }
            if Some(header.shape) == vm.intrinsics.sloppy_arguments_shape {
                return copy_sloppy_arguments(vm, id, header, max_len);
            }
            if header.shape == ShapeId::DICT
                && header.aux_u32 == crate::builtins::regexp::REGEXP_STRING_ITER
            {
                return crate::builtins::regexp::collect_match_all_direct(vm, id, max_len);
            }
            None
        }
        _ => None,
    }
}

#[inline(never)]
pub(crate) fn array_from_direct_shortcut(vm: &mut Vm, window: usize, argc: u8) -> Value {
    if argc < 1
        || vm.regs.get(window + 1).and_then(|v| v.as_object()) != vm.intrinsics.array_ctor
        || (argc > 1 && !vm.regs.get(window + 3).is_some_and(|v| v.is_undefined()))
    {
        return Value::EMPTY;
    }
    let Some(items) = vm.regs.get(window + 2).copied() else {
        return Value::EMPTY;
    };
    try_collect_direct(vm, items, DIRECT_FAST_MAX_LEN).unwrap_or(Value::EMPTY)
}

#[inline(never)]
pub(crate) fn spread_array_fast(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> bool {
    if (payload >> 8) as u8 != 1 {
        return false;
    }
    let source = pin.reg(usize::from(payload as u8));
    let Some(array) = try_collect_direct(vm, source, DIRECT_FAST_MAX_LEN) else {
        return false;
    };
    pin.set_reg(usize::from(decode_bx(word) as u8), array);
    true
}

/// Collects what `source` yields as a built-in iterable into a fresh dense array, or `None`
/// when a page changed how it iterates or `source` is anything else.
pub(crate) fn collect_plain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
) -> Result<Option<Value>, JsError> {
    if let Some(array) = try_collect_direct(vm, source, DIRECT_FAST_MAX_LEN) {
        return Ok(Some(array));
    }
    collect_plain_after_direct(vm, host, source)
}

/// Collects built-in iterables that `try_collect_direct` already declined, avoiding a second
/// direct-copy probe after `spread_array_fast` or `array_from_direct_shortcut`.
#[rustfmt::skip]
pub(crate) fn collect_plain_after_direct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
) -> Result<Option<Value>, JsError> {
    if let Some(id) = source.as_object() {
        let header = vm.heap.header(id);
        match header.kind {
            ObjectKind::Array
                if header.shape == ShapeId::DENSE_ARRAY
                    && header.proto == vm.intrinsics.array_proto
                    && builtin::is_intact(vm) =>
            {
                let len = vm
                    .heap
                    .elements_of(id)
                    .map_or(0, |eid| vm.heap.elements.len(eid) as usize);
                charge_dense_spread(vm, len)?;
                if len >= LARGE_SPREAD_ELEMENTS as usize {
                    vm.safe_point(host);
                }
                if let Some(array) =
                    copy_dense_elements(vm, id, crate::builtins::MAX_DENSE_ARRAY_LEN as usize)
                {
                    return Ok(Some(array));
                }
            }
            ObjectKind::Set if is_plain_set(vm, id) => {
                let payload = vm.heap.header(id).payload as u32;
                let len = vm
                    .heap
                    .sets
                    .get_raw(payload)
                    .map_or(0, |table| table.len());
                charge_dense_spread(vm, len)?;
                if len >= LARGE_SPREAD_ELEMENTS as usize {
                    vm.safe_point(host);
                }
                if let Some(array) = copy_set_table(
                    vm,
                    payload,
                    crate::builtins::MAX_DENSE_ARRAY_LEN as usize,
                ) {
                    return Ok(Some(array));
                }
            }
            ObjectKind::Ordinary if Some(header.shape) == vm.intrinsics.collection_iterator_shape => {
                if let Some((target, weak::SET_VALUES, Some(0))) = plain_set_iterator(vm, id) {
                    let payload = vm.heap.header(target).payload as u32;
                    let len = vm
                        .heap
                        .sets
                        .get_raw(payload)
                        .map_or(0, |table| table.len());
                    charge_dense_spread(vm, len)?;
                    if len >= LARGE_SPREAD_ELEMENTS as usize {
                        vm.safe_point(host);
                    }
                    if let Some(array) = copy_set_table(
                        vm,
                        payload,
                        crate::builtins::MAX_DENSE_ARRAY_LEN as usize,
                    ) {
                        vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
                        return Ok(Some(array));
                    }
                }
                if let Some((target, kind @ (weak::MAP_KEYS | weak::MAP_VALUES), Some(0))) =
                    plain_map_iterator(vm, id)
                {
                    let payload = vm.heap.header(target).payload as u32;
                    let len = vm
                        .heap
                        .maps
                        .get_raw(payload)
                        .map_or(0, |table| table.len());
                    charge_dense_spread(vm, len)?;
                    if len >= LARGE_SPREAD_ELEMENTS as usize {
                        vm.safe_point(host);
                    }
                    if let Some(array) = copy_map_column_table(
                        vm,
                        payload,
                        kind == weak::MAP_KEYS,
                        crate::builtins::MAX_DENSE_ARRAY_LEN as usize,
                    ) {
                        vm.heap.set_inline_primitive(id, 1, Value::UNDEFINED);
                        return Ok(Some(array));
                    }
                }
            }
            ObjectKind::Ordinary if header.shape == ShapeId::DICT => {
                let rx_iter = crate::builtins::regexp::collect_match_all_iter(vm, host, id)?;
                if rx_iter.is_some() { return Ok(rx_iter); }
            }
            ObjectKind::TypedArray => {
                if let Some(array) = crate::vm::iter::seq::clone_plain_typed(vm, header)? {
                    return Ok(Some(array));
                }
            }
            ObjectKind::Generator => {
                if let Some(next) = builtin::plain_generator_next(vm, id) {
                    return collect_generator_array(vm, host, source, id, next).map(Some);
                }
            }
            _ => {}
        }
    }
    let mut items = Vec::new();
    if !flatten_plain(vm, host, source, false, &mut items)? { return Ok(None); }
    Ok(Some(new_array(vm, kind_from_values_owned(items))))
}

fn flatten_values_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &[Value],
) -> Result<Vec<Value>, JsError> {
    let mut out = Vec::new();
    for &value in values {
        if !flatten_plain(vm, host, value, values.len() > 1, &mut out)? {
            let (iterator, next) = get_iterator(vm, host, value)?;
            flatten_iterator(vm, host, iterator, next, &mut out)?;
        }
    }
    Ok(out)
}

pub(crate) fn spread_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Vec<Value>, JsError> {
    let start = base + usize::from(start);
    let window = vm.regs.get(start..start + usize::from(count));
    let values: SmallVec<[Value; 8]> = window.unwrap_or(&[]).into();
    flatten_values(vm, host, &values)
}

pub(crate) fn spread_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<Value>, JsError> {
    flatten_values(vm, host, &[value])
}

/// Minimum plain-array spread length that checks for a due collection before cloning. Prevents a
/// quiet loop's long check stride from delaying collection across repeated megabyte copies.
const LARGE_SPREAD_ELEMENTS: u32 = 16_384;

fn collect_generator_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    id: ObjectId,
    next: Value,
) -> Result<Value, JsError> {
    let root_base = vm.enter_roots();
    vm.root_temp(source);
    vm.root_temp(next);
    let outcome = match resume::collect_array(vm, host, id) {
        Ok(core::ops::ControlFlow::Break(array)) => Ok(array),
        Ok(core::ops::ControlFlow::Continue(mut items)) => {
            flatten_iterator(vm, host, source, next, &mut items)
                .map(|()| new_array(vm, kind_from_values_owned(items)))
        }
        Err(err) => Err(err),
    };
    vm.exit_roots(root_base);
    outcome
}

fn try_spread_complete_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    id: ObjectId,
) -> Result<Option<Value>, JsError> {
    let Some(kind) = complete_elements(vm, id) else {
        return Ok(None);
    };
    let len = kind.len();
    if len < LARGE_SPREAD_ELEMENTS {
        let kind = kind.clone();
        charge_dense_spread(vm, len as usize)?;
        return Ok(Some(new_array(vm, kind)));
    }
    charge_dense_spread(vm, len as usize)?;
    vm.safe_point(host);
    let source = vm
        .regs
        .get(base + usize::from(start))
        .and_then(|value| value.as_object());
    if let Some(kind) = source.and_then(|id| complete_elements(vm, id)) {
        let kind = kind.clone();
        return Ok(Some(new_array(vm, kind)));
    }
    Ok(None)
}

fn flatten_to_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
) -> Result<Value, JsError> {
    let mut items = Vec::new();
    flatten_iterator(vm, host, iterator, next, &mut items)?;
    for &item in &items {
        if item.is_gc_managed() {
            vm.root_temp(item);
        }
    }
    Ok(new_array(vm, kind_from_values_owned(items)))
}

fn array_from_custom_ordinary(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
) -> Result<Value, JsError> {
    let base_roots = vm.enter_roots();
    vm.root_temp(value);
    let outcome = match crate::vm::collect_custom_iterable_to_array(vm, host, value, id) {
        Ok(crate::vm::CustomCollect::Array(array)) => Ok(array),
        Ok(crate::vm::CustomCollect::Fallback(iterator, next)) => {
            flatten_to_array(vm, host, iterator, next)
        }
        Ok(crate::vm::CustomCollect::None) => get_iterator(vm, host, value)
            .and_then(|(iterator, next)| flatten_to_array(vm, host, iterator, next)),
        Err(err) => Err(err),
    };
    vm.exit_roots(base_roots);
    outcome
}

fn array_from_single_spread(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    value: Value,
) -> Result<Value, JsError> {
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        match header.kind {
            ObjectKind::Generator => {
                if let Some(next) = builtin::plain_generator_next(vm, id) {
                    return collect_generator_array(vm, host, value, id, next);
                }
            }
            ObjectKind::Ordinary
                if header.shape != ShapeId::DICT
                    && Some(header.shape) != vm.intrinsics.collection_iterator_shape
                    && Some(header.shape) != vm.intrinsics.array_iterator_shape
                    && Some(header.shape) != vm.intrinsics.sloppy_arguments_shape
                    && header.elements.is_none() =>
            {
                return array_from_custom_ordinary(vm, host, value, id);
            }
            ObjectKind::Array => {
                if let Some(array) = try_spread_complete_array(vm, host, base, start, id)? {
                    return Ok(array);
                }
            }
            _ => {}
        }
    }
    let base_roots = vm.enter_roots();
    vm.root_temp(value);
    let outcome = (|| -> Result<Value, JsError> {
        if crate::builtins::array::from::can_collect_plain(vm, value)
            && let Some(array) = collect_plain_after_direct(vm, host, value)?
        {
            return Ok(array);
        }
        let (iterator, next) = get_iterator(vm, host, value)?;
        flatten_to_array(vm, host, iterator, next)
    })();
    vm.exit_roots(base_roots);
    outcome
}

/// Creates an array from what the registers iterate over. The copy of a single plain array
/// keeps the compact form of its elements.
#[inline(never)]
pub(crate) fn array_from_spread(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
    if count == 1
        && let Some(value) = vm.regs.get(base + usize::from(start)).copied()
    {
        return array_from_single_spread(vm, host, base, start, value);
    }
    let base_roots = vm.enter_roots();
    let outcome =
        spread_arguments(vm, host, base, start, count).map(|values| array_from_values(vm, &values));
    vm.exit_roots(base_roots);
    outcome
}

/// Creates an object with `properties` on a shape that all objects made this way share. The
/// caller keeps the values alive and picks a `class` with a slot for each of them.
pub(crate) fn object_with<const N: usize>(
    vm: &mut Vm,
    class: SlabClass,
    mut header: ObjHeader,
    flags: PropertyFlags,
    properties: [(Atom, Value); N],
) -> ObjectId {
    header.shape = ShapeId::EMPTY;
    for (atom, _) in properties {
        header.shape = vm.heap.shapes.transition_engine(header.shape, atom, flags);
    }
    let id = vm.rooted_alloc_object(class, header);
    for (slot, (_, value)) in (0..).zip(properties) {
        vm.heap.set_inline_value(id, slot, value);
    }
    id
}
pub(crate) fn array_from_values(vm: &mut Vm, values: &[Value]) -> Value {
    let base_roots = vm.enter_roots();
    for &value in values {
        if value.is_gc_managed() {
            vm.root_temp(value);
        }
    }
    let array = new_array(vm, kind_from_values(values));
    vm.exit_roots(base_roots);
    array
}

/// Reads the values where the literal computed them. They stay in their registers until the
/// array holds them, so they need neither a copy nor roots of their own.
pub(crate) fn array_from_window(vm: &mut Vm, base: usize, start: u8, count: u8) -> Value {
    let start = base + usize::from(start);
    array_from_registers(vm, start..start + usize::from(count))
}

/// Builds a dense array by copying one packed primitive literal from `chunk`.
/// Fuel is charged before cloning so tight loops cannot bypass the work budget.
pub(crate) fn array_from_const(
    vm: &mut Vm,
    chunk: ChunkId,
    index: usize,
) -> Result<Value, JsError> {
    let len = {
        let body = vm.chunk_body(chunk)?;
        let Some(entry) = body.const_arrays().get(index) else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "const array out of range",
            ));
        };
        entry.len()
    };
    vm.charge_work(len as u64)?;
    let kind = vm
        .chunk_body(chunk)?
        .const_arrays()
        .get(index)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "const array out of range"))?
        .to_elements_kind();
    Ok(new_array(vm, kind))
}

pub(crate) fn array_from_registers(vm: &mut Vm, range: Range<usize>) -> Value {
    let kind = kind_from_values(vm.regs.get(range).unwrap_or(&[]));
    new_array(vm, kind)
}

/// Creates an array of `kind`. Something else must keep the values alive until this returns,
/// because the array is allocated after its elements.
pub(crate) fn new_array(vm: &mut Vm, kind: ElementsKind) -> Value {
    let elements = if matches!(kind, ElementsKind::Empty) {
        None
    } else {
        Some(vm.heap.alloc_elements(kind))
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap
            .alloc_dense_array_cell(elements, vm.intrinsics.array_proto)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = ObjHeader::new(ObjectKind::Array);
        header.shape = ShapeId::DENSE_ARRAY;
        header.proto = vm.intrinsics.array_proto;
        header.elements = elements;
        Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
    }
}

/// Joins the parts of a template that are all text or numbers and short, as most are.
pub(crate) fn short_template(vm: &mut Vm, base: usize, start: u8, count: u8) -> Option<Value> {
    let first = base + usize::from(start);
    let parts = vm.regs.get(first..first + usize::from(count))?;
    let text = vm.heap.strings.short_template(parts)?;
    Some(Value::from_string(text))
}

/// Joins the parts of an addition chain when all are short ASCII primitives.
/// Returns `None` for anything that needs conversion through the host.
pub(crate) fn short_add_join(vm: &mut Vm, base: usize, start: u8, count: u8) -> Option<Value> {
    let first = base + usize::from(start);
    let parts = vm.regs.get(first..first + usize::from(count))?;
    let text = vm.heap.strings.join_add_fast(parts)?;
    Some(Value::from_string(text))
}

/// Joins all other templates. The interpreter loop has tried `short_template` before this.
pub(crate) fn template_concat_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
    let values = collect_window_values(vm, base, start, count);
    let mut result: Option<StringId> = None;
    for value in values {
        let base = vm.enter_roots();
        vm.root_temp(value);
        if let Some(left) = result {
            vm.root_temp(Value::from_string(left));
        }
        let converted = ops::to_string_value_with_host(vm, host, value);
        vm.exit_roots(base);
        let text = converted?;
        let Some(id) = text.as_string() else {
            return Err(type_error("string conversion failed"));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.concat(left, id)?,
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}

/// Joins an addition chain with `ToPrimitive(Default)` conversion in operand order.
/// Objects and symbols convert through the host and may throw or run page code.
pub(crate) fn add_join_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
    let values = collect_window_values(vm, base, start, count);
    let mut result: Option<StringId> = None;
    for value in values {
        let base = vm.enter_roots();
        vm.root_temp(value);
        if let Some(left) = result {
            vm.root_temp(Value::from_string(left));
        }
        let converted = ops::to_add_string(vm, host, value);
        vm.exit_roots(base);
        let text = converted?;
        let Some(id) = text.as_string() else {
            return Err(type_error("string conversion failed"));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.concat(left, id)?,
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}

/// Where the body of a generator function starts, and the chunk for the code before it once a
/// call has made that. `None` means that the code of the function is not in memory.
pub(super) fn prologue_of(vm: &mut Vm, chunk: ChunkId) -> Option<Prologue> {
    if let Some(prologue) = vm.chunks.prologue(chunk) {
        return Some(prologue);
    }
    let end = vm.chunks.get(chunk)?.as_resident()?.body_start();
    let prologue = Prologue { end, chunk: None };
    vm.chunks.set_prologue(chunk, prologue);
    Some(prologue)
}

fn build_prologue_chunk(
    vm: &mut Vm,
    original: ChunkId,
    prefix_end: usize,
) -> Result<ChunkId, JsError> {
    let body = vm
        .chunks
        .get(original)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| internal_error("generator chunk is not resident"))?;
    let end = prefix_end.min(body.code.len());
    let mut code = Vec::with_capacity(end + 3);
    code.extend_from_slice(&body.code[..end]);
    code.extend_from_slice(&[
        encode_abx(Opcode::Ext, ExtOp::Yield as u8, 0),
        0,
        encode_abx(Opcode::Return, 0, 0),
    ]);
    let mut spans = body.spans.unpack();
    spans.resize(end, Span::default());
    spans.resize(end + 3, body.source_span);
    let (spans, span_index) = SpanTable::pack_indexed(&spans);
    // Body handlers start at or after `end` and do not belong to the prologue slice.
    // Filtering keeps only parameter-setup handlers so the shortened chunk verifies.
    let handlers = body
        .handlers()
        .iter()
        .copied()
        .filter(|h| {
            (h.try_start as usize) < end
                && (h.try_end as usize) <= end
                && (h.handler_pc as usize) < end
        })
        .collect();
    let cold = ChunkBody::pack_cold(
        body.atoms().to_vec(),
        handlers,
        body.child_chunks().to_vec(),
        body.const_arrays().into(),
        span_index,
        0,
    );
    let mut chunk = ChunkBody {
        name: body.name,
        inferred_name: body.inferred_name,
        flags: ChunkFlags((body.flags.0 & !ChunkFlags::SCAN_MASK) | PROLOGUE_CHUNK_FLAG),
        param_count: body.param_count,
        length: body.length,
        max_regs: body.max_regs,
        code: code.into_boxed_slice(),
        consts: body.consts.clone(),
        ics: body.ics.clone(),
        ic_atoms: body.ic_atoms.clone(),
        pics: body.pics.clone(),
        upvalues: body.upvalues.clone(),
        spans,
        source_span: body.source_span,
        cold,
        expected_slots: body.expected_slots,
        ctor_samples: body.ctor_samples,
        source_id: 0,
    };
    chunk.set_class_defs(body.class_defs().into());
    let chunk = crate::compiler::bytecode::VerifiedChunkBody::verify_inner(chunk)
        .map_err(crate::parser::PError::into_inner)?;
    let sid = vm.chunks.source_id_of(original);
    let id = vm.chunks.push(chunk);
    vm.chunks.set_chunk_source_id(id, sid);
    Ok(id)
}

/// Returns the chunk that executes only the generator parameter prologue. It exists once per
/// function, because calls would otherwise fill the memory with copies.
pub(super) fn prologue_chunk(
    vm: &mut Vm,
    original: ChunkId,
    prologue: Prologue,
) -> Result<ChunkId, JsError> {
    if let Some(chunk) = prologue.chunk {
        return Ok(chunk);
    }
    let built = build_prologue_chunk(vm, original, prologue.end as usize)?;
    let prologue = Prologue {
        chunk: Some(built),
        ..prologue
    };
    vm.chunks.set_prologue(original, prologue);
    Ok(built)
}

/// Runs a generator parameter prologue to its marker yield or completion.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_prologue_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    chunk: ChunkId,
    gen_id: ObjectId,
    this: Value,
    args: &[Value],
    guarded: bool,
) -> Result<(), JsError> {
    if !guarded {
        let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
            return Err(stack_error());
        };
        let vm = &mut *guard.vm;
        return run_prologue_frame_inner(vm, host, closure, chunk, gen_id, this, args);
    }
    run_prologue_frame_inner(vm, host, closure, chunk, gen_id, this, args)
}
fn run_prologue_frame_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    chunk: ChunkId,
    gen_id: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    crate::vm::VmRunGuard::run(vm, |vm| {
        let frames_len = vm.frames.len();
        let handles_len = vm.handle_stack.len();
        crate::vm::call::push_invoke_frame(vm, closure, chunk, this, args)?;
        vm.clear_leftovers(args.len());
        let mut cold = CallFrameCold::new();
        cold.dynamic_env = Some(gen_id);
        let Some(cold_id) = vm.alloc_cold_frame(cold) else {
            return Err(crate::error::range_error(
                "Maximum call stack size exceeded",
            ));
        };
        let cold_idx = cold_id.raw();
        if let Some(frame) = vm.frames.last_mut() {
            frame.add_flags(FRAME_HAS_COLD);
            frame.set_cold_idx(cold_idx);
        }
        while let RunStep::TierUpYield = vm.run_bytecode(host) {}
        let outcome = if let Some(error) = vm.terminated_error().or_else(|| vm.pending_error.take())
        {
            vm.pending_throw = None;
            Err(error)
        } else if let Some(value) = vm.pending_throw.take() {
            Err(crate::vm::exception::thrown_to_error(vm, host, value))
        } else {
            Ok(())
        };
        while vm.frames.len() > frames_len {
            crate::vm::call::pop_frame_for_unwind(vm);
        }
        vm.handle_stack.truncate(handles_len);
        outcome
    })
}
