// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Join formatting, splice and sort, searching, ES2023 copies, and iterators.

use alloc::format;
use alloc::vec::Vec;

use super::array_ops::{DenseHit, IndexEqMode};
use super::sort_host::{collect_sortable, sort_defined_values, sort_generic};
use super::*;
use super::join::{self, COMMA};
use crate::builtins::{Host, err, fresh_object, make_array, to_str};
use crate::heap::{ElementsKind, ObjectKind, SlabClass};
use crate::platform::math;
use crate::string::{Text, TextBuilder, invalid_string_length};
use crate::value::{ShapeId, StringId, Value};
use crate::vm::{get_property, ops, set_property};

pub(super) fn to_string_id_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<StringId> {
    if let Some(id) = value.as_string() {
        return Ok(id);
    }
    to_str(vm, host, value)
}

pub(super) fn join_to_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    separator: Value,
) -> R<Value> {
    let base = vm.enter_roots();
    vm.root_temp(target);
    vm.root_temp(separator);
    let mut entered = false;
    let outcome = (|| -> R<Value> {
        let len = length_of(vm, host, target)?;
        let mut sep = TextBuilder::default();
        if separator.is_undefined() {
            sep.push_text(COMMA);
        } else {
            let id = to_string_id_value(vm, host, separator)?;
            sep.push_string(&vm.heap.strings, id);
        }
        if len == 0 {
            return Ok(Value::from_string(StringId::EMPTY));
        }
        if let Some(id) = target.as_object() {
            if !super::format::enter_active_join(vm, id) {
                return Ok(Value::from_string(StringId::EMPTY));
            }
            entered = true;
        }
        let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
        write_join_parts(vm, host, target, len, sep.as_text(), &mut out)?;
        let (id, buf) = out.try_finish_pooled(&mut vm.heap.strings)?;
        vm.scratch.put_bytes(buf);
        Ok(Value::from_string(id))
    })();
    if entered {
        super::format::leave_active_join(vm);
    }
    vm.exit_roots(base);
    outcome
}

fn join_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    out: &mut TextBuilder,
) -> R<()> {
    let object_id = target.as_object();
    if let Some(id) = object_id
        && vm.active_joins.contains(&id)
    {
        return Ok(());
    }
    // Nested arrays recurse in Rust without re-entering JS, so count each level against the
    // native stack budget while letting cyclic arrays above short-circuit to empty text.
    let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    };
    let vm = &mut *guard.vm;
    let base = vm.enter_roots();
    vm.root_temp(target);
    let mut entered = false;
    let outcome = (|| -> R<()> {
        let len = length_of(vm, host, target)?;
        if len == 0 {
            return Ok(());
        }
        if let Some(id) = object_id {
            if !super::format::enter_active_join(vm, id) {
                return Ok(());
            }
            entered = true;
        }
        write_join_parts(vm, host, target, len, COMMA, out)
    })();
    if entered {
        super::format::leave_active_join(vm);
    }
    vm.exit_roots(base);
    outcome
}

fn write_join_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    len: u64,
    separator: Text<'_>,
    out: &mut TextBuilder,
) -> R<()> {
    let dense = target
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Array);
    let mut index = 0;
    while index < len {
        if let Some(id) = dense {
            let (next, work) = join::push_dense_run(&vm.heap, id, index, len, separator, out);
            vm.charge_work(work)?;
            if out.is_failed() {
                return Err(invalid_string_length());
            }
            if next != index {
                index = next;
                continue;
            }
        }
        let written = out.len();
        if index > 0 {
            out.push_text(separator);
        }
        let value = get_at(vm, host, target, index)?;
        append_join_element(vm, host, value, out)?;
        if out.is_failed() {
            return Err(invalid_string_length());
        }
        vm.charge_work((out.len() - written) as u64)?;
        index += 1;
    }
    Ok(())
}

pub(super) fn append_join_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut TextBuilder,
) -> R<()> {
    if value.is_nullish() || out.push_primitive(&vm.heap.strings, value) {
        return Ok(());
    }
    if let Some(object_id) = value.as_object() {
        let header = vm.heap.header(object_id);
        if header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && header.proto == vm.intrinsics.array_proto
            && crate::vm::name_lists::clean_to_primitive_protos(vm)
        {
            return join_into(vm, host, value, out);
        }
    }
    let id = to_str(vm, host, value)?;
    out.push_string(&vm.heap.strings, id);
    Ok(())
}

enum EqualSpliceOutcome {
    Small([Value; 4], usize),
    Kind(ElementsKind),
    Bail,
    Fallback,
}

fn splice_equal_in_place(
    vm: &mut Vm,
    elements: ElementsId,
    begin: usize,
    end: usize,
    delete_count: u32,
    items: &[Value],
) -> EqualSpliceOutcome {
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
        return EqualSpliceOutcome::Bail;
    };
    match &mut *kind {
        ElementsKind::PackedI32(data) if items.iter().all(|v| v.is_i32()) => {
            let del = if delete_count <= 4 {
                let mut buf = [Value::EMPTY; 4];
                for (slot, &n) in buf.iter_mut().zip(&data[begin..end]) {
                    *slot = Value::from_i32(n);
                }
                EqualSpliceOutcome::Small(buf, delete_count as usize)
            } else {
                EqualSpliceOutcome::Kind(ElementsKind::PackedI32(data[begin..end].to_vec()))
            };
            for (slot, &v) in data[begin..end].iter_mut().zip(items) {
                *slot = v.as_i32_unchecked();
            }
            del
        }
        ElementsKind::PackedValues(data) => {
            if data[begin..end].iter().any(|v| v.is_empty()) {
                return EqualSpliceOutcome::Bail;
            }
            let del = if delete_count <= 4 {
                let mut buf = [Value::EMPTY; 4];
                buf[..delete_count as usize].copy_from_slice(&data[begin..end]);
                EqualSpliceOutcome::Small(buf, delete_count as usize)
            } else {
                EqualSpliceOutcome::Kind(array_ops::kind_from_values(&data[begin..end]))
            };
            data[begin..end].copy_from_slice(items);
            del
        }
        _ => EqualSpliceOutcome::Fallback,
    }
}

#[inline(always)]
fn splice_one_i32_fast(vm: &mut Vm, id: ObjectId, proto: ObjectId, window: usize) -> Option<Value> {
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    let flag_mask = FLAG_EXTENSIBLE
        | FLAG_FROZEN
        | FLAG_SEALED
        | FLAG_SHARED_ELEMENTS
        | FLAG_IS_PROTO
        | FLAG_INLINE_ELEMENTS;
    if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64
        || word0 as u32 != ShapeId::DENSE_ARRAY.0
        || (word0 >> 32) as u32 != proto.raw()
        || (word3 as u16) & flag_mask != FLAG_EXTENSIBLE
        || !array_species_is_default(vm)
    {
        return None;
    }
    let elements = ElementsId::from_raw(word1 as u32)?;
    let &[arg0, arg1, item0] = vm.regs.get(window + 2..window + 5)? else {
        return None;
    };
    if arg1.as_i32() != Some(1) || !item0.is_i32() {
        return None;
    }
    let start_raw = if arg0.is_undefined() {
        0
    } else {
        arg0.as_i32()?
    };
    let old = {
        let mut kind = vm.heap.elements.get_mut(elements)?;
        let ElementsKind::PackedI32(data) = &mut *kind else {
            return None;
        };
        let len = data.len() as u32;
        let begin = if start_raw < 0 {
            (i64::from(len) + i64::from(start_raw)).max(0) as usize
        } else {
            (start_raw as usize).min(data.len())
        };
        if begin >= data.len() {
            return None;
        }
        if vm.fuel != u64::MAX {
            drop(kind);
            if !vm.try_charge_work(2) {
                return Some(Value::EMPTY);
            }
            let mut kind = vm.heap.elements.get_mut(elements)?;
            let ElementsKind::PackedI32(data) = &mut *kind else {
                return None;
            };
            let old = data[begin];
            data[begin] = item0.as_i32_unchecked();
            old
        } else {
            let old = data[begin];
            data[begin] = item0.as_i32_unchecked();
            old
        }
    };
    Some(super::concat::alloc_inline_values(
        vm,
        proto,
        &[Value::from_i32(old)],
    ))
}

/// Direct shortcut for dense `Array.prototype.splice` with integer bounds and default species.
/// Bails with `Value::EMPTY` on holes, non-i32 bounds, or custom protocols to run the generic path.
#[inline(never)]
pub(crate) fn splice_fast(vm: &mut Vm, window: usize, argc: u8) -> Value {
    let Some(&this) = vm.regs.get(window + 1) else {
        return Value::EMPTY;
    };
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let Some(proto) = vm.intrinsics.array_proto else {
        return Value::EMPTY;
    };
    if argc == 3
        && let Some(out) = splice_one_i32_fast(vm, id, proto, window)
    {
        return out;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != Some(proto)
        || header.flags
            & (FLAG_EXTENSIBLE | FLAG_FROZEN | FLAG_SEALED | FLAG_SHARED_ELEMENTS | FLAG_IS_PROTO)
            != FLAG_EXTENSIBLE
        || !array_species_is_default(vm)
    {
        return Value::EMPTY;
    }
    let is_inline = header.flags & FLAG_INLINE_ELEMENTS != 0;
    let len = if is_inline {
        header.aux_u32
    } else if let Some(elements) = header.elements {
        let Some(kind) = vm.heap.elements.get(elements) else {
            return Value::EMPTY;
        };
        if matches!(kind, ElementsKind::Sparse(_)) {
            return Value::EMPTY;
        }
        kind.len()
    } else {
        0
    };
    if argc == 0 {
        return super::concat::alloc_empty_array(vm, proto);
    }
    let Some(&arg0) = vm.regs.get(window + 2) else {
        return Value::EMPTY;
    };
    let start = if arg0.is_undefined() {
        0
    } else if let Some(n) = arg0.as_i32() {
        if n < 0 {
            (i64::from(len) + i64::from(n)).max(0) as u32
        } else {
            (n as u32).min(len)
        }
    } else {
        return Value::EMPTY;
    };
    let delete_count = if argc < 2 {
        len - start
    } else {
        let Some(&arg1) = vm.regs.get(window + 3) else {
            return Value::EMPTY;
        };
        if arg1.is_undefined() {
            0
        } else if let Some(n) = arg1.as_i32() {
            if n <= 0 {
                0
            } else {
                (n as u32).min(len - start)
            }
        } else {
            return Value::EMPTY;
        }
    };
    let item_count = u32::from(argc.saturating_sub(2));
    let new_len = u64::from(len - delete_count) + u64::from(item_count);
    if new_len > u64::from(MAX_DENSE_ARRAY_LEN) {
        return Value::EMPTY;
    }
    if new_len > u64::from(len) && !crate::vm::inherits_no_index(vm, Some(proto)) {
        return Value::EMPTY;
    }
    let mut items_buf: smallvec::SmallVec<[Value; 8]> = smallvec::SmallVec::new();
    if item_count > 0 {
        let end_reg = window + 2 + usize::from(argc);
        let Some(slice) = vm.regs.get(window + 4..end_reg) else {
            return Value::EMPTY;
        };
        items_buf.extend_from_slice(slice);
    }
    let items: &[Value] = &items_buf;
    let moved = if item_count == delete_count {
        u64::from(delete_count) + u64::from(item_count)
    } else {
        u64::from(len - start) + u64::from(item_count)
    };
    if vm.fuel != u64::MAX && !vm.try_charge_work(moved.min(u64::from(u32::MAX)) as u32) {
        return Value::EMPTY;
    }
    if item_count == 0 && delete_count == 0 {
        return super::concat::alloc_empty_array(vm, proto);
    }
    let elements = if is_inline {
        let check_end = if item_count == delete_count {
            start + delete_count
        } else {
            len
        };
        for i in start..check_end {
            if vm.heap.inline_value(id, i as u8).is_empty() {
                return Value::EMPTY;
            }
        }
        let Some(elements) = vm.heap.own_elements(id) else {
            return Value::EMPTY;
        };
        elements
    } else if let Some(elements) = header.elements {
        elements
    } else {
        if item_count > 0 {
            let kind = array_ops::kind_from_values(items);
            let elements = vm.heap.alloc_elements(kind);
            let mut h = vm.heap.header(id);
            h.elements = Some(elements);
            vm.heap.set_header(id, &h);
        }
        return super::concat::alloc_empty_array(vm, proto);
    };
    let begin = start as usize;
    let end = (start + delete_count) as usize;
    if item_count == delete_count {
        match splice_equal_in_place(vm, elements, begin, end, delete_count, items) {
            EqualSpliceOutcome::Small(buf, count) => {
                return super::concat::alloc_inline_values(vm, proto, &buf[..count]);
            }
            EqualSpliceOutcome::Kind(deleted) => {
                return array_from_kind(vm, deleted).unwrap_or(Value::EMPTY);
            }
            EqualSpliceOutcome::Bail => return Value::EMPTY,
            EqualSpliceOutcome::Fallback => {}
        }
    }
    let deleted = {
        let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
            return Value::EMPTY;
        };
        match &*kind {
            ElementsKind::PackedValues(data) => {
                if data[begin..len as usize].iter().any(|v| v.is_empty()) {
                    return Value::EMPTY;
                }
            }
            ElementsKind::InlineValue(v) if begin == 0 && len == 1 && v.is_empty() => {
                return Value::EMPTY;
            }
            _ => {}
        }
        let Some(deleted) =
            array_ops::splice_dense(&mut kind, start, delete_count, items, u64::from(len))
        else {
            return Value::EMPTY;
        };
        deleted
    };
    let dlen = deleted.len() as usize;
    if dlen <= 4 {
        let mut buf = [Value::EMPTY; 4];
        if let Some(dense) = deleted.as_dense() {
            match dense {
                crate::heap::DenseView::Empty => {}
                crate::heap::DenseView::I32(data) => {
                    for (slot, &n) in buf.iter_mut().zip(data) {
                        *slot = Value::from_i32(n);
                    }
                }
                crate::heap::DenseView::F64(data) => {
                    for (slot, &f) in buf.iter_mut().zip(data) {
                        *slot = Value::from_f64(f);
                    }
                }
                crate::heap::DenseView::Values(data) => {
                    buf[..data.len()].copy_from_slice(data);
                }
            }
            return super::concat::alloc_inline_values(vm, proto, &buf[..dlen]);
        }
    }
    array_from_kind(vm, deleted).unwrap_or(Value::EMPTY)
}

pub(super) fn splice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        root_args(vm, args);
        let len = length_of(vm, host, this)?;
        let (start, delete_count, items) = splice_plan(vm, host, args, len)?;
        let target = species_create(vm, host, this, delete_count)?;
        if target.is_none()
            && let (Ok(start32), Ok(delete32)) = (u32::try_from(start), u32::try_from(delete_count))
            && let moved = (len - start) + items.len() as u64
            && let Some(id) = charged_dense_range(vm, this, moved, start..len)?
        {
            let item_count = items.len() as u32;
            let new_len = len
                .saturating_sub(delete_count)
                .saturating_add(u64::from(item_count));
            let new_start = array_len(vm, id);
            let new_count = new_len.saturating_sub(u64::from(new_start));
            if let Ok(new_count32) = u32::try_from(new_count)
                && proto_range_clear(vm, id, new_start, new_count32)
                && let Some(elements) = vm.heap.elements_of(id)
            {
                let deleted = vm.heap.elements.get_mut(elements).and_then(|mut kind| {
                    array_ops::splice_dense(&mut kind, start32, delete32, items, len)
                });
                if let Some(deleted) = deleted {
                    return array_from_kind(vm, deleted);
                }
            }
        }
        let plan = SplicePlan {
            len,
            start,
            delete_count,
            items,
            species_target: target,
        };
        splice_generic(vm, host, this, &plan)
    })
}

fn splice_plan<'a>(
    vm: &mut Vm,
    host: Host<'_>,
    args: &'a [Value],
    len: u64,
) -> R<(u64, u64, &'a [Value])> {
    let start = normalize_index_u64(vm, host, arg(args, 0), len, 0)?;
    let delete_count = splice_delete_count(vm, host, args, len, start)?;
    let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
    Ok((start, delete_count, items))
}

fn spliced_length(len: u64, delete_count: u64, item_count: u64) -> R<u64> {
    let new_len = u128::from(len) - u128::from(delete_count) + u128::from(item_count);
    if new_len > u128::from(MAX_SAFE_LENGTH_U64) {
        return Err(err(ErrorKind::TypeError, "Invalid array length"));
    }
    Ok(new_len as u64)
}

struct SplicePlan<'a> {
    len: u64,
    start: u64,
    delete_count: u64,
    items: &'a [Value],
    species_target: Option<Value>,
}

fn splice_delete_count(vm: &mut Vm, host: Host<'_>, args: &[Value], len: u64, at: u64) -> R<u64> {
    let remaining = len - at;
    if args.is_empty() {
        return Ok(0);
    }
    if args.len() < 2 {
        return Ok(remaining);
    }
    let count_value = arg(args, 1);
    let number = if let Some(int) = count_value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, count_value)?
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(remaining);
    }
    let capped = math::trunc(number).min(remaining as f64);
    Ok(capped as u64)
}

fn splice_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_value: Value,
    plan: &SplicePlan<'_>,
) -> R<Value> {
    let SplicePlan {
        len,
        start,
        delete_count,
        items,
        species_target,
    } = *plan;
    let deleted_end = start + delete_count;
    let mut removed = Vec::new();
    for index in start..deleted_end {
        if let Some(value) = present_at(vm, host, target_value, index)? {
            vm.root_temp(value);
            if let Some(result) = species_target {
                create_data_property_or_throw(vm, host, result, index - start, value)?;
            } else {
                removed.push(value);
            }
        } else if species_target.is_none() {
            removed.push(Value::EMPTY);
        }
    }
    if let Some(result) = species_target {
        write_length(vm, host, result, delete_count)?;
    }
    let item_count = items.len() as u64;
    let new_len = spliced_length(len, delete_count, item_count)?;
    if item_count < delete_count {
        let delta = delete_count - item_count;
        for index in deleted_end..len {
            copy_position(vm, host, target_value, index, index - delta)?;
        }
        let mut cursor = len;
        while cursor > new_len {
            cursor -= 1;
            delete_at(vm, host, target_value, cursor)?;
        }
    } else if item_count > delete_count {
        let delta = item_count - delete_count;
        let mut cursor = len;
        while cursor > deleted_end {
            cursor -= 1;
            copy_position(vm, host, target_value, cursor, cursor + delta)?;
        }
    }
    for (offset, &value) in items.iter().enumerate() {
        put_at(vm, host, target_value, start + offset as u64, value)?;
    }
    write_length(vm, host, target_value, new_len)?;
    match species_target {
        Some(result) => Ok(result),
        None => make_array_owned(vm, removed),
    }
}

pub(super) fn require_comparator(vm: &Vm, comparator: Value) -> R<()> {
    if comparator.is_undefined() || is_callable(vm, comparator) {
        return Ok(());
    }
    Err(err(
        ErrorKind::TypeError,
        &format!(
            "The comparison function must be either a function or undefined: {}",
            crate::builtins::describe::value_text(vm, comparator)
        ),
    ))
}

#[derive(Clone, Copy)]
enum NumericDenseKind {
    I32,
    F64,
    ValuesI32,
    ValuesF64,
}

/// Scans `PackedValues` once to separate all-`i32` arrays from mixed finite numbers.
/// Stops at the first hole, non-number, `NaN`, or infinity so the array stays untouched.
fn classify_numeric_values(data: &[Value]) -> Option<NumericDenseKind> {
    let mut all_i32 = true;
    for &value in data {
        if value.is_i32() {
            continue;
        }
        if !value.is_f64() || !value.as_f64_unchecked().is_finite() {
            return None;
        }
        all_i32 = false;
    }
    Some(if all_i32 {
        NumericDenseKind::ValuesI32
    } else {
        NumericDenseKind::ValuesF64
    })
}

/// Sorts dense numeric arrays in place after verifying mutability and charging O(n log n)
/// fuel, returning `Ok(false)` untouched on any non-number, non-finite float, or hole.
fn try_sort_numeric_dense(vm: &mut Vm, target: Value, len: u64, descending: bool) -> R<bool> {
    let Some(id) = charged_dense_range(vm, target, 0, 0..0)? else {
        return Ok(false);
    };
    let Some(elements) = vm.heap.elements_of(id) else {
        return Ok(false);
    };
    let Some(numeric_kind) = (match vm.heap.elements.get(elements) {
        Some(ElementsKind::PackedI32(data)) if data.len() as u64 == len => {
            Some(NumericDenseKind::I32)
        }
        Some(ElementsKind::InlineI32 { len: n, .. }) if u64::from(*n) == len && *n <= 3 => {
            Some(NumericDenseKind::I32)
        }
        Some(ElementsKind::PackedF64(data))
            if data.len() as u64 == len && data.iter().all(|value| value.is_finite()) =>
        {
            Some(NumericDenseKind::F64)
        }
        Some(ElementsKind::PackedValues(data)) if data.len() as u64 == len => {
            classify_numeric_values(data)
        }
        _ => None,
    }) else {
        return Ok(false);
    };
    vm.charge_work(len.saturating_mul(u64::from(64 - len.leading_zeros())))?;
    let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements) else {
        return Ok(false);
    };
    match (&mut *kind, numeric_kind) {
        (ElementsKind::PackedI32(data), _) => {
            crate::builtins::sort::sort_i32_numeric(data, descending);
            Ok(true)
        }
        (ElementsKind::InlineI32 { len: n, data }, _) => {
            crate::builtins::sort::sort_i32_numeric(&mut data[..usize::from(*n)], descending);
            Ok(true)
        }
        (ElementsKind::PackedF64(data), _) => {
            crate::builtins::sort::sort_f64_numeric(data, descending);
            Ok(true)
        }
        (ElementsKind::PackedValues(data), NumericDenseKind::ValuesI32) => {
            crate::builtins::sort::sort_values_i32_numeric(data, descending);
            Ok(true)
        }
        (ElementsKind::PackedValues(data), NumericDenseKind::ValuesF64) => {
            crate::builtins::sort::sort_values_f64_numeric(data, descending);
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[optimize(size)]
pub(super) fn sort_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    comparator: Value,
    len: u64,
) -> R<()> {
    if len < 2 {
        return Ok(());
    }
    if comparator.is_undefined() {
        if let Some(id) = charged_dense(vm, target, len * u64::from(64 - len.leading_zeros()))?
            && let Some((elements, mut kind)) = take_kind(vm, id)
        {
            if matches!(kind, ElementsKind::Sparse(_)) {
                restore_kind(vm, elements, kind);
            } else {
                root_kind_values(vm, &kind);
                let outcome = array_ops::sort_default_lex(&mut kind, vm);
                restore_kind(vm, elements, kind);
                if outcome? {
                    return Ok(());
                }
            }
        }
    } else if let Some(descending) = crate::vm::trivial_sub_comparator(vm, comparator)
        && try_sort_numeric_dense(vm, target, len, descending)?
    {
        return Ok(());
    }
    sort_generic(vm, host, target, comparator, len)
}

#[optimize(size)]
pub(super) fn sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let comparator = arg(args, 0);
        vm.root_temp(comparator);
        require_comparator(vm, comparator)?;
        let len = length_of(vm, host, this)?;
        sort_array_like(vm, host, this, comparator, len)?;
        Ok(this)
    })
}

pub(super) fn slice_to_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    start: u64,
    end: u64,
    len: u64,
) -> R<Value> {
    if let (Ok(start32), Ok(end32)) = (u32::try_from(start), u32::try_from(end))
        && let Some(id) = target.as_object().filter(|&id| {
            let header = vm.heap.header(id);
            header.kind == ObjectKind::Array && header.shape != ShapeId::DICT
        })
        && let Some(sliced) = vm
            .heap
            .elements_of(id)
            .and_then(|elements| vm.heap.elements.get(elements))
            .and_then(|kind| {
                let has_holes = match kind {
                    ElementsKind::PackedValues(data) => data
                        .get(start32 as usize..(end32 as usize).min(data.len()))
                        .is_some_and(|slice| slice.iter().any(|value| value.is_empty())),
                    _ => false,
                };
                if has_holes || u64::from(kind.len()) != len {
                    return None;
                }
                array_ops::slice_dense(kind, start32, end32)
            })
    {
        vm.charge_work(end.saturating_sub(start))?;
        return array_from_kind(vm, sliced);
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let mut values: Vec<Value> = Vec::new();
        for index in start..end {
            if let Some(value) = present_at(vm, host, target, index)? {
                vm.root_temp(value);
                values.push(value);
            } else {
                values.push(Value::EMPTY);
            }
        }
        make_array_owned(vm, values)
    })
}

fn same_value_zero(vm: &Vm, left: Value, right: Value) -> bool {
    if left.is_number() && right.is_number() {
        Value::same_value_zero(left, right)
    } else {
        ops::strict_eq_value(vm, left, right)
    }
}

fn from_index(vm: &mut Vm, host: Host<'_>, value: Value, len: u64) -> R<u64> {
    let relative = relative_index(vm, host, value, len)?;
    Ok(relative.clamp(0, len as i64) as u64)
}

pub(super) fn at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        let index = relative_index(vm, host, arg(args, 0), len)?;
        if index < 0 || index >= len as i64 {
            return Ok(Value::UNDEFINED);
        }
        get_at(vm, host, this, index as u64)
    })
}

pub(super) fn index_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::from_i32(-1));
        }
        let search = arg(args, 0);
        let from = from_index(vm, host, arg(args, 1), len)?;
        let hit: DenseHit =
            array_ops::search_dense_fwd(vm, this, search, from, len, IndexEqMode::StrictEq);
        if !hit.is_bail() {
            let visited = hit
                .index()
                .map_or(len, |i| u64::from(i) + 1)
                .saturating_sub(from);
            vm.charge_work(visited)?;
            return Ok(hit
                .index()
                .map_or(Value::from_i32(-1), |i| index_key(u64::from(i))));
        }
        for index in from..len {
            if let Some(value) = present_at(vm, host, this, index)?
                && ops::strict_eq_value(vm, value, search)
            {
                return Ok(index_key(index));
            }
        }
        Ok(Value::from_i32(-1))
    })
}

pub(super) fn rindex(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::from_i32(-1));
        }
        let search = arg(args, 0);
        let len_i64 = len as i64;
        let start = if args.len() < 2 {
            len_i64 - 1
        } else {
            let relative = relative_index(vm, host, args[1], len)?;
            relative.min(len_i64 - 1)
        };
        if start < 0 {
            return Ok(Value::from_i32(-1));
        }
        let start_u64 = start as u64;
        let hit: DenseHit = array_ops::search_dense_rev(vm, this, search, start_u64, len);
        if !hit.is_bail() {
            let visited = hit
                .index()
                .map_or(start_u64 + 1, |i| start_u64 + 1 - u64::from(i));
            vm.charge_work(visited)?;
            return Ok(hit
                .index()
                .map_or(Value::from_i32(-1), |i| index_key(u64::from(i))));
        }
        let mut cursor = start;
        while cursor >= 0 {
            let index = cursor as u64;
            if let Some(value) = present_at(vm, host, this, index)?
                && ops::strict_eq_value(vm, value, search)
            {
                return Ok(index_key(index));
            }
            cursor -= 1;
        }
        Ok(Value::from_i32(-1))
    })
}

pub(super) fn includes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(FALSE);
        }
        let search = arg(args, 0);
        let from = from_index(vm, host, arg(args, 1), len)?;
        let hit: DenseHit =
            array_ops::search_dense_fwd(vm, this, search, from, len, IndexEqMode::SameValueZero);
        if !hit.is_bail() {
            let visited = hit
                .index()
                .map_or(len, |i| u64::from(i) + 1)
                .saturating_sub(from);
            vm.charge_work(visited)?;
            return Ok(if hit.index().is_some() { TRUE } else { FALSE });
        }
        for index in from..len {
            let value = get_at(vm, host, this, index)?;
            if same_value_zero(vm, value, search) {
                return Ok(TRUE);
            }
        }
        Ok(FALSE)
    })
}

#[optimize(size)]
pub(super) fn sorted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let comparator = arg(args, 0);
    require_comparator(vm, comparator)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(comparator);
        let len = length_of(vm, host, this)?;
        if len > u64::from(u32::MAX) {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        let (mut values, undefined_count) = collect_sortable(vm, host, this, len, false)?;
        sort_defined_values(vm, host, &mut values, comparator)?;
        values.resize(values.len() + undefined_count as usize, Value::UNDEFINED);
        make_array_owned(vm, values)
    })
}

#[rustfmt::skip]
// The inline slots of an iterator, in the order make_array_iterator defines them.
const FIELD_TARGET: u8 = 0;
const FIELD_INDEX: u8 = 1;
const FIELD_KIND: u8 = 2;

pub(super) fn make_array_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> R<Value> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert undefined or null to object",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        if let Some(shape) = vm.intrinsics.array_iterator_shape
            && let proto @ Some(_) = vm.intrinsics.array_iterator.proto
        {
            let class = SlabClass::Class2;
            let id = fresh_object(vm, ObjectKind::Ordinary, class, shape, proto);
            vm.heap.set_inline_value(id, FIELD_TARGET, this);
            vm.heap
                .set_inline_value(id, FIELD_INDEX, Value::from_i32(0));
            vm.heap
                .set_inline_value(id, FIELD_KIND, Value::from_i32(kind));
            return Ok(Value::from_object(id));
        }
        let Some(array_proto) = vm.intrinsics.array_proto else {
            return Err(err(ErrorKind::InternalError, "missing Array.prototype"));
        };
        let proto_value = get_property(
            vm,
            host,
            Value::from_object(array_proto),
            Atom::ARRAY_ITER_PROTO,
        )?;
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class2,
            ShapeId::EMPTY,
            proto_value.as_object(),
        );
        let iterator = Value::from_object(id);
        vm.root_temp(iterator);
        // Other attributes would turn the iterator into a dictionary. No script sees the fields.
        let flags = PropertyFlags::DEFAULT;
        let index = Value::from_i32(0);
        let kind_value = Value::from_i32(kind);
        crate::builtins::object::define_data(vm, id, Atom::ARRAY_ITER_TARGET, this, flags)?;
        crate::builtins::object::define_data(vm, id, Atom::ARRAY_ITER_INDEX, index, flags)?;
        crate::builtins::object::define_data(vm, id, Atom::ARRAY_ITER_KIND, kind_value, flags)?;
        let shape = vm.heap.header(id).shape;
        vm.intrinsics.array_iterator_shape = (shape != ShapeId::DICT).then_some(shape);
        Ok(iterator)
    })
}

pub(crate) fn keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 0)
}

pub(super) fn values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 1)
}

pub(crate) fn entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    make_array_iterator(vm, host, this, 2)
}

pub(super) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let item = iterator_step(vm, host, this)?;
    crate::vm::make_iter_result(vm, item.unwrap_or(Value::UNDEFINED), item.is_none())
}

/// Creates the iterator that a loop over `array` would have at `position`.
pub(crate) fn iterator_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    position: i32,
) -> R<Value> {
    iterator_at_kind(vm, host, array, position, 1)
}

pub(crate) fn iterator_at_kind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    position: i32,
    kind: i32,
) -> R<Value> {
    let iterator = make_array_iterator(vm, host, array, kind)?;
    let slot = Atom::ARRAY_ITER_INDEX;
    set_property(vm, host, iterator, slot, Value::from_i32(position), false)?;
    Ok(iterator)
}

/// Advances an unchanged iterator over the elements of a typed array, or over an array element
/// that is present. Every other case returns `None` before anything changed.
fn step_in_place(vm: &mut Vm, this: Value) -> R<Option<Value>> {
    let Some(id) = this.as_object() else {
        return Ok(None);
    };
    if Some(vm.heap.header(id).shape) != vm.intrinsics.array_iterator_shape {
        return Ok(None);
    }
    let target = vm.heap.inline_value(id, FIELD_TARGET);
    let index = vm.heap.inline_value(id, FIELD_INDEX).as_i32();
    let (Some(source), Some(index)) = (target.as_object(), index) else {
        return Ok(None);
    };
    if vm.heap.inline_value(id, FIELD_KIND).as_i32() != Some(1) || index == i32::MAX {
        return Ok(None);
    }
    let value = match vm.heap.kind_of(source) {
        ObjectKind::Array => vm
            .heap
            .array_elem_get(source, &vm.heap.header(source), index as u32),
        ObjectKind::TypedArray => {
            let length = crate::builtins::typed_array::view::iteration_length(vm, target)?;
            if length.is_none_or(|length| index as u64 >= length) {
                return Ok(None);
            }
            crate::vm::property::typed_array_get(vm, source, index as u32)
        }
        _ => None,
    };
    if value.is_some() {
        let next = Value::from_i32(index + 1);
        vm.heap.set_inline_value(id, FIELD_INDEX, next);
    }
    Ok(value)
}

/// Advances an array iterator and returns its next value, or `None` at the end.
pub(crate) fn iterator_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> R<Option<Value>> {
    if let Some(value) = step_in_place(vm, this)? {
        return Ok(Some(value));
    }
    with_roots(vm, |vm| {
        vm.root_temp(this);
        super::iter_slots::require_own_iterator_slots(vm, this)?;
        let kind_slot = Atom::ARRAY_ITER_KIND;
        let kind_value = get_property(vm, host, this, kind_slot)?;
        let Some(kind) = kind_value.as_i32() else {
            return Err(err(
                ErrorKind::TypeError,
                "Array Iterator next called on incompatible receiver",
            ));
        };
        let target_slot = Atom::ARRAY_ITER_TARGET;
        let target = get_property(vm, host, this, target_slot)?;
        if target.is_undefined() {
            return Ok(None);
        }
        vm.root_temp(target);
        let len = match crate::builtins::typed_array::view::iteration_length(vm, target)? {
            Some(len) => len,
            None => length_of(vm, host, target)?,
        };
        let index_slot = Atom::ARRAY_ITER_INDEX;
        let index_value = get_property(vm, host, this, index_slot)?;
        let index = to_length(vm, host, index_value)?;
        if index >= len {
            let _ = set_property(vm, host, this, target_slot, Value::UNDEFINED, false)?;
            return Ok(None);
        }
        let value = match kind {
            0 => index_key(index),
            1 => get_at(vm, host, target, index)?,
            _ => {
                let element = get_at(vm, host, target, index)?;
                vm.root_temp(element);
                make_array(vm, &[index_key(index), element])?
            }
        };
        vm.root_temp(value);
        let next_index = Value::from_number((index + 1) as f64);
        let _ = set_property(vm, host, this, index_slot, next_index, false)?;
        Ok(Some(value))
    })
}
