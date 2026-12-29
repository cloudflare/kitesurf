// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator parameter-prologue execution, spread flattening, and array builders.

use super::*;
use crate::builtins::array_ops::{kind_from_values, kind_from_values_owned};
use crate::builtins::collections::{self, weak};
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, ExtOp, Opcode, Prologue, SpanTable, encode_abx};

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

fn range_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid array length")
}

/// Reserves room for `added` values, failing as an array that is too long would.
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
    let chunks = len as u64 / DENSE_SPREAD_CHUNK;
    if chunks > 0 {
        vm.charge_work(chunks * crate::vm::NATIVE_WORK_PER_STEP)?;
    }
    Ok(())
}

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
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        cursor = next_cursor;
    }
    Ok(())
}

fn flatten_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    loop {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        push_rooted(vm, out, item);
    }
}

    let header = vm.heap.header(id);
    }
    }
}

/// The items of an array that iterates as it did before any page script ran, or `None` when
/// reading the items could run page code.
pub fn plain_array_items(vm: &mut Vm, value: Value) -> Option<Vec<Value>> {
    let mut items = Vec::new();
    complete_elements(vm, value.as_object()?)?.append_to(&mut items);
    Some(items)
}

    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Vec<Value>, JsError> {
    let base = vm.enter_roots();
        vm.root_temp(value);
    }
    let outcome = flatten_values_inner(vm, host, values);
    vm.exit_roots(base);
    outcome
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

    root_appended(vm, out, start, root_items);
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
fn plain_map_iterator(vm: &mut Vm, id: ObjectId) -> Option<(ObjectId, u32, u64)> {
    let header = vm.heap.header(id);
    let kind = header.aux_u32;
        || header.proto != vm.intrinsics.map_iterator.proto
        || !(weak::MAP_KEYS..=weak::MAP_ENTRIES).contains(&kind)
    {
        return None;
    }
    let target = vm.heap.inline_value(id, 0).as_object()?;
    let position = vm.heap.inline_value(id, 1).as_f64()?;
    is_plain_map(vm, target).then_some((target, kind, position as u64))
}

/// Appends what the rest of a plain `Map`, or a plain `Map` iterator, yields. Returns `false`
/// when `id` is neither, leaving `out` as it was.
fn flatten_plain_map(
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    let (iterator, target, kind, start) = match plain_map_iterator(vm, id) {
        Some((target, kind, cursor)) => (Some(id), target, kind, cursor),
        None if is_plain_map(vm, id) => (None, id, weak::MAP_ENTRIES, 0),
        None => return Ok(false),
    };
    let mut pairs: SmallVec<[(Value, Value); 8]> = SmallVec::new();
    let mut cursor = start;
    let payload = vm.heap.header(target).payload as u32;
    if let Some(table) = vm.heap.maps.get_raw(payload) {
    if pairs.len() >= LARGE_SPREAD_ELEMENTS as usize {
        let still_plain = match iterator {
            Some(id) => plain_map_iterator(vm, id) == Some((target, kind, start)),
            None => is_plain_map(vm, target),
        };
    }
    let added = pairs.len();
    reserve_spread(out, added)?;
    charge_dense_spread(vm, added)?;
    let fresh = kind == weak::MAP_ENTRIES;
    for (key, value) in pairs {
    }
    Ok(true)
}

/// The target, kind and position of an array iterator that no page has changed.
fn plain_array_iterator(vm: &mut Vm, id: ObjectId) -> Option<(ObjectId, i32, i32)> {
    let header = vm.heap.header(id);
    let plain = Some(header.shape) == vm.intrinsics.array_iterator_shape
        && header.proto == vm.intrinsics.array_iterator.proto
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
        }
    }
    // An exhausted array iterator drops its target, so growing the array later cannot resume it.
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

/// Copies a plain `Set` into a fresh dense array without an intermediate `Vec`. A table with
/// removed entries leaves it to the `Vec` path. The caller keeps `id` rooted.
fn clone_plain_set_array(vm: &mut Vm, id: ObjectId) -> Result<Option<Value>, JsError> {
    let payload = vm.heap.header(id).payload as u32;
    let len = {
        if table.len() != entries.len()
            || entries.len() > crate::builtins::MAX_DENSE_ARRAY_LEN as usize
        {
            return Ok(None);
        entries.len()
    };
    charge_dense_spread(vm, len)?;
    let kind = match vm.heap.sets.get_raw(payload) {
        Some(table) => kind_from_values(table.entries()),
        None => ElementsKind::Empty,
/// Collects what `source` yields as a built-in iterable into a fresh dense array, or `None`
/// when a page changed how it iterates or `source` is anything else.
pub(crate) fn collect_plain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
) -> Result<Option<Value>, JsError> {
                if let Some(array) = crate::vm::iter::seq::clone_plain_typed(vm, header)? {
    }
    let mut items = Vec::new();
    Ok(Some(new_array(vm, kind_from_values_owned(items))))
}

fn flatten_values_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Vec<Value>, JsError> {
    let mut out = Vec::new();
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
    if count == 1
        && let Some(value) = vm.regs.get(base + usize::from(start)).copied()
        && let Some(array) = collect_plain(vm, host, value)?
}

        header.shape = vm.heap.shapes.transition_engine(header.shape, atom, flags);
pub(crate) fn array_from_values(vm: &mut Vm, values: &[Value]) -> Value {
    let base_roots = vm.enter_roots();
    for &value in values {
        if value.is_gc_managed() {
            vm.root_temp(value);
        }
    }
    vm.exit_roots(base_roots);
}

    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Value, JsError> {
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
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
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
        name: body.name,
        param_count: body.param_count,
        max_regs: body.max_regs,
        consts: body.consts.clone(),
        ics: body.ics.clone(),
        pics: body.pics.clone(),
        upvalues: body.upvalues.clone(),
        source_span: body.source_span,
        expected_slots: body.expected_slots,
        ctor_samples: body.ctor_samples,
    };
    let id = vm.chunks.push(chunk);
    Ok(id)
}

    vm: &mut Vm,
    original: ChunkId,
) -> Result<ChunkId, JsError> {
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
        let Some(cold_id) = vm.alloc_cold_frame(cold) else {
            return Err(crate::error::range_error(
                "Maximum call stack size exceeded",
            ));
        };
        let cold_idx = cold_id.raw();
        let outcome = if let Some(error) = vm.terminated_error().or_else(|| vm.pending_error.take())
        {
}
