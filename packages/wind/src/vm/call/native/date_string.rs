// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::date::cache as date_cache;
use crate::builtins::regexp;
use crate::builtins::typed_array::view::{buffer_info, buffer_is_immutable, view_parts};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::builtins::{date_math, math_ops, number_ops, string_ops};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::string::{StringKind, Text};
use crate::value::{ObjectId, StringId, Value};
use crate::vm::exception;
use crate::vm::packed::Packed;
use crate::vm::Vm;

use crate::vm::ops;

use super::{Native, Shortcut, bool_value, number, weak_map_value};

#[inline(never)]
pub(super) fn string_case(vm: &mut Vm, this: Value, to_upper: bool) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let Some(Text::Latin1(bytes)) = vm.heap.strings.text(id) else {
        return Value::EMPTY;
    };
    let Some(mapped) = string_ops::case_ascii_short(bytes, to_upper) else {
        return Value::EMPTY;
    };
    if vm.charge_work(bytes.len() as u64).is_err() {
        return Value::EMPTY;
    }
    let result = match mapped {
        None => id,
        Some((buf, len)) => vm.heap.strings.alloc_short_ascii(buf, len),
    };
    Value::from_string(result)
}

#[inline(never)]
pub(super) fn string_replace(vm: &mut Vm, this: Value, search: Value, with: Value) -> Value {
    let Some(this) = this.as_string() else {
        return Value::EMPTY;
    };
    let Some(search) = search.as_string() else {
        return Value::EMPTY;
    };
    let Some(with) = with.as_string() else {
        return Value::EMPTY;
    };
    let ids = [this, search, with];
    let Some((result, work)) =
        crate::builtins::string::replace::replace_first(&mut vm.heap.strings, ids)
    else {
        return Value::EMPTY;
    };
    if vm.charge_work(work).is_err() {
        return Value::EMPTY;
    }
    Value::from_string(result)
}

#[inline]
pub(super) fn date_time(vm: &Vm, this: Value) -> Option<f64> {
    let id = this.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Date).then(|| f64::from_bits(header.payload))
}

#[cold]
#[inline(never)]
pub(super) fn date_set_time(vm: &mut Vm, this: Value, time: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    if vm.heap.kind_of(id) != ObjectKind::Date {
        return Value::EMPTY;
    }
    let Some(time) = time.as_f64() else {
        return Value::EMPTY;
    };
    let clipped = date_math::time_clip(time);
    let mut header = vm.heap.header(id);
    header.payload = clipped.to_bits();
    vm.heap.set_header(id, &header);
    number(clipped)
}

#[inline(never)]
pub(super) fn date_part(vm: &Vm, host: &dyn HostHooks<Vm>, field: u8, this: Value) -> Value {
    let Some(t) = date_time(vm, this) else {
        return Value::EMPTY;
    };
    if !t.is_finite() {
        return Value::from_f64(f64::NAN);
    }
    let local = t + f64::from(host.local_tz_offset_ms(t));
    if !local.is_finite() {
        return Value::from_f64(f64::NAN);
    }
    let parts = date_cache::parts(local as i64);
    let value = match field {
        0 => parts.year,
        1 => i32::from(parts.month),
        2 => i32::from(parts.date),
        3 => i32::from(parts.week_day),
        4 => i32::from(parts.hours),
        5 => i32::from(parts.minutes),
        6 => i32::from(parts.seconds),
        _ => i32::from(parts.millis),
    };
    Value::from_i32(value)
}

#[inline(never)]
pub(super) fn weak_map_get(vm: &Vm, this: Value, key: Value, has_only: bool) -> Value {
    let Some(value) = weak_map_value(vm, this, key) else {
        return Value::EMPTY;
    };
    if has_only {
        bool_value(value.is_some())
    } else {
        value.unwrap_or(Value::UNDEFINED)
    }
}

#[inline(never)]
pub(super) fn extreme_f64(a: f64, b: f64, smaller: bool) -> Value {
    let pair = [a, b];
    number(if smaller {
        math_ops::min(&pair)
    } else {
        math_ops::max(&pair)
    })
}

/// Returns the buffer, byte offset, and length of an ordinary in-bounds DataView. `None` leaves
/// detached, external, resizable, shared, tracking, or out-of-bounds views to the generic path.
#[inline]
pub(super) fn fast_data_view(vm: &Vm, this: Value) -> Option<(ObjectId, usize, usize)> {
    let id = this.as_object()?;
    let parts = view_parts(vm, id)?;
    if TypedArrayKind::from_code(parts.kind).is_some() || parts.tracking {
        return None;
    }
    let info = buffer_info(vm, parts.buffer)?;
    if info.detached || info.external.is_some() || info.resizable || info.growable || info.shared {
        return None;
    }
    let start = parts.byte_offset as usize;
    let length = parts.length as usize;
    if start.checked_add(length)? > info.len as usize {
        return None;
    }
    Some((parts.buffer, start, length))
}

/// Converts an offset that is already a number without calling any conversion code. Non-numbers
/// and offsets outside the range of `u32` return `None` so the function handles them itself.
#[inline]
pub(super) fn fast_dv_offset(value: Value) -> Option<u32> {
    if let Some(int) = value.as_i32() {
        return u32::try_from(int).ok();
    }
    let number = value.as_f64()?;
    if number.is_nan() {
        return Some(0);
    }
    let trunc = number.trunc();
    if !(0.0..=f64::from(u32::MAX)).contains(&trunc) {
        return None;
    }
    Some(trunc as u32)
}

/// Reads a float64 from an ordinary in-bounds DataView without the generic wrappers.
/// `Value::EMPTY` leaves every other case to the built-in function.
#[inline(never)]
pub(super) fn dv_get_f64(vm: &Vm, this: Value, first: Value, second: Value, count: usize) -> Value {
    let Some((buffer, start, length)) = fast_data_view(vm, this) else {
        return Value::EMPTY;
    };
    let Some(offset) = fast_dv_offset(first) else {
        return Value::EMPTY;
    };
    let offset = offset as usize;
    if offset.checked_add(8).is_none_or(|end| end > length) {
        return Value::EMPTY;
    }
    let Some(at) = start.checked_add(offset) else {
        return Value::EMPTY;
    };
    let Some(end) = at.checked_add(8) else {
        return Value::EMPTY;
    };
    let little = count > 1 && ops::to_boolean(vm, second);
    let payload = vm.heap.header(buffer).payload as u32;
    let Some(data) = vm.heap.array_buffers.get_raw(payload) else {
        return Value::EMPTY;
    };
    let Some(bytes) = data
        .owned()
        .and_then(|bytes| bytes.get(at..end))
        .and_then(|bytes| bytes.try_into().ok())
    else {
        return Value::EMPTY;
    };
    let raw = if little {
        u64::from_le_bytes(bytes)
    } else {
        u64::from_be_bytes(bytes)
    };
    Value::from_number(f64::from_bits(raw))
}

/// Writes a float64 to an ordinary in-bounds DataView without the generic wrappers.
/// `Value::EMPTY` leaves every other case to the built-in function.
#[inline(never)]
pub(super) fn dv_set_f64(
    vm: &mut Vm,
    window: usize,
    this: Value,
    first: Value,
    second: Value,
    count: usize,
) -> Value {
    let Some((buffer, start, length)) = fast_data_view(vm, this) else {
        return Value::EMPTY;
    };
    if buffer_is_immutable(vm, buffer) {
        return Value::EMPTY;
    }
    let Some(offset) = fast_dv_offset(first) else {
        return Value::EMPTY;
    };
    let offset = offset as usize;
    if offset.checked_add(8).is_none_or(|end| end > length) || !second.is_number() {
        return Value::EMPTY;
    }
    let Some(value) = second.as_f64() else {
        return Value::EMPTY;
    };
    let little = if count > 2 {
        let third = vm.regs.get(window + 4).copied().unwrap_or_default();
        ops::to_boolean(vm, third)
    } else {
        false
    };
    let Some(at) = start.checked_add(offset) else {
        return Value::EMPTY;
    };
    let Some(end) = at.checked_add(8) else {
        return Value::EMPTY;
    };
    let raw = value.to_bits();
    let bytes = if little {
        raw.to_le_bytes()
    } else {
        raw.to_be_bytes()
    };
    let payload = vm.heap.header(buffer).payload as u32;
    let Some(mut data) = vm.heap.array_buffers.get_raw_mut_same_bytes(payload) else {
        return Value::EMPTY;
    };
    let Some(slot) = data.owned_mut().and_then(|bytes| bytes.get_mut(at..end)) else {
        return Value::EMPTY;
    };
    slot.copy_from_slice(&bytes);
    Value::UNDEFINED
}

/// Formats primitive numbers with small integer digit counts without a full
/// builtin call, leaving boxing, large magnitudes and errors to `number_to_fixed`.
#[inline(never)]
pub(super) fn to_fixed_short(vm: &mut Vm, this: Value, digits: Value) -> Value {
    let Some(value) = this.as_f64() else {
        return Value::EMPTY;
    };
    let digits = if digits.is_undefined() {
        0
    } else {
        let Some(int) = digits.as_i32() else {
            return Value::EMPTY;
        };
        let Ok(digits) = u32::try_from(int) else {
            return Value::EMPTY;
        };
        digits
    };
    let mut buffer = [0; number_ops::FIXED_DIGITS];
    let Some(text) = number_ops::short_fixed(value, digits, &mut buffer) else {
        return Value::EMPTY;
    };
    Value::from_string(vm.heap.strings.intern_ascii(text))
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn extended_shortcut(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    window: usize,
    argc: u8,
    this: Value,
    first: Value,
    second: Value,
) -> u64 {
    if shortcut == Shortcut::BIND {
        return crate::builtins::function::bind_plain_closure(
            vm, window, argc, this, first, second,
        )
        .to_bits();
    }
    #[cfg(test)]
    let before = super::footprint(vm);
    let value = extra_shortcut(vm, host, shortcut, this, first, second, usize::from(argc));
    if value.is_empty() {
        return Value::EMPTY.to_bits();
    }
    #[cfg(test)]
    assert_eq!(super::footprint(vm), before, "{shortcut:?} needs a call");
    value.to_bits()
}

#[inline(never)]
pub(super) fn regexp_packed(
    vm: &mut Vm,
    shortcut: Shortcut,
    this: Value,
    first: Value,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    let result = if shortcut == Shortcut::REGEXP_EXEC {
        regexp::exec_shortcut(vm, this, first)
    } else {
        regexp::test_shortcut(vm, this, first)
    };
    match result {
        Ok(value) => value.to_bits(),
        Err(error) => {
            super::super::store_pc(vm, resume_pc);
            Packed::from(exception::raise_error(vm, instr_pc, error)).to_bits()
        }
    }
}

#[inline]
pub(crate) fn is_fast_getter(vm: &Vm, callee: ObjectId) -> bool {
    Native::find(vm, callee).is_some_and(|native| {
        matches!(
            native.shortcut,
            Shortcut::DV_BYTE_LENGTH
                | Shortcut::AB_BYTE_LENGTH
                | Shortcut::MAP_SIZE
                | Shortcut::SET_SIZE
        )
    })
}

#[inline(never)]
pub(crate) fn run_fast_getter(vm: &Vm, callee: ObjectId, id: ObjectId) -> Value {
    let Some(native) = Native::find(vm, callee) else {
        return Value::EMPTY;
    };
    match native.shortcut {
        Shortcut::DV_BYTE_LENGTH => dv_byte_length_id(vm, id),
        Shortcut::AB_BYTE_LENGTH => ab_byte_length_id(vm, id),
        Shortcut::MAP_SIZE => map_size_id(vm, id),
        Shortcut::SET_SIZE => set_size_id(vm, id),
        _ => Value::EMPTY,
    }
}

#[inline]
fn dv_byte_length_id(vm: &Vm, id: ObjectId) -> Value {
    let Some((_, _, length)) = fast_data_view(vm, Value::from_object(id)) else {
        return Value::EMPTY;
    };
    Value::from_u32(length as u32)
}

#[inline]
fn ab_byte_length_id(vm: &Vm, id: ObjectId) -> Value {
    let Some(info) = buffer_info(vm, id) else {
        return Value::EMPTY;
    };
    if info.shared || info.external.is_some() {
        return Value::EMPTY;
    }
    if info.detached {
        Value::ZERO
    } else {
        Value::from_u32(info.len)
    }
}

#[inline]
fn map_size_id(vm: &Vm, id: ObjectId) -> Value {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map {
        return Value::EMPTY;
    }
    let Some(table) = vm.heap.maps.get_raw(payload) else {
        return Value::EMPTY;
    };
    Value::from_u32(table.len() as u32)
}

#[inline]
fn set_size_id(vm: &Vm, id: ObjectId) -> Value {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Set {
        return Value::EMPTY;
    }
    let Some(table) = vm.heap.sets.get_raw(payload) else {
        return Value::EMPTY;
    };
    Value::from_u32(table.len() as u32)
}

#[inline(never)]
fn getter_shortcut(vm: &Vm, shortcut: Shortcut, this: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    match shortcut {
        Shortcut::DV_BYTE_LENGTH => dv_byte_length_id(vm, id),
        Shortcut::AB_BYTE_LENGTH => ab_byte_length_id(vm, id),
        Shortcut::MAP_SIZE => map_size_id(vm, id),
        Shortcut::SET_SIZE => set_size_id(vm, id),
        _ => Value::EMPTY,
    }
}

#[inline(always)]
fn extra_shortcut(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    this: Value,
    first: Value,
    second: Value,
    count: usize,
) -> Value {
    match shortcut {
        Shortcut::DV_BYTE_LENGTH
        | Shortcut::AB_BYTE_LENGTH
        | Shortcut::MAP_SIZE
        | Shortcut::SET_SIZE => getter_shortcut(vm, shortcut, this),
        Shortcut::CODE_POINT_AT => code_point_at(vm, this, first, count),
        Shortcut::RANDOM => math_random(host),
        Shortcut::NUMBER_TO_STRING => number_to_string(vm, this, first, count),
        Shortcut::PARSE_INT => parse_int_short(vm, first, second, count),
        Shortcut::STRING_SLICE => string_slice(vm, this, first, second, count),
        _ => Value::EMPTY,
    }
}

#[cold]
#[inline(never)]
fn code_point_at_slow(vm: &mut Vm, id: StringId, at: u32) -> Value {
    let Some(unit) = vm.heap.strings.unit_at(id, at) else {
        return Value::UNDEFINED;
    };
    if (0xD800..=0xDBFF).contains(&unit)
        && let Some(second) = vm.heap.strings.unit_at(id, at + 1)
        && (0xDC00..=0xDFFF).contains(&second)
    {
        let code = 0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
        return Value::from_i32(code as i32);
    }
    Value::from_i32(i32::from(unit))
}

#[inline(always)]
fn code_point_at(vm: &mut Vm, this: Value, first: Value, count: usize) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let index = if count == 0 || first.is_undefined() {
        0
    } else {
        let Some(index) = first.as_i32() else {
            return Value::EMPTY;
        };
        index
    };
    if index < 0 {
        return Value::UNDEFINED;
    }
    let at = index as u32;
    if let Some(data) = vm.heap.strings.get(id) {
        match &data.kind {
            StringKind::Ascii(text) => {
                return text
                    .as_bytes()
                    .get(at as usize)
                    .map_or(Value::UNDEFINED, |&byte| Value::from_i32(i32::from(byte)));
            }
            StringKind::Latin1(bytes) => {
                return bytes
                    .get(at as usize)
                    .map_or(Value::UNDEFINED, |&byte| Value::from_i32(i32::from(byte)));
            }
            StringKind::Utf16(units) => {
                let Some(&unit) = units.get(at as usize) else {
                    return Value::UNDEFINED;
                };
                if (0xD800..=0xDBFF).contains(&unit)
                    && let Some(&second) = units.get(at as usize + 1)
                    && (0xDC00..=0xDFFF).contains(&second)
                {
                    let code = 0x1_0000
                        + ((u32::from(unit) - 0xD800) << 10)
                        + (u32::from(second) - 0xDC00);
                    return Value::from_i32(code as i32);
                }
                return Value::from_i32(i32::from(unit));
            }
            _ => {}
        }
    }
    code_point_at_slow(vm, id, at)
}

fn math_random(host: &mut dyn HostHooks<Vm>) -> Value {
    let value = host.random_f64();
    Value::from_f64(
        if value.is_finite() && (0.0..1.0).contains(&value) && value != 0.0 {
            value
        } else {
            0.0
        },
    )
}

#[inline(never)]
fn number_to_string(vm: &mut Vm, this: Value, first: Value, count: usize) -> Value {
    if !this.is_number() {
        return Value::EMPTY;
    }
    let radix = if count == 0 || first.is_undefined() {
        10u32
    } else {
        let Some(radix) = first.as_i32() else {
            return Value::EMPTY;
        };
        if !(2..=36).contains(&radix) {
            return Value::EMPTY;
        }
        radix as u32
    };
    if radix == 10 {
        return vm
            .heap
            .strings
            .primitive_text(this)
            .map_or(Value::EMPTY, Value::from_string);
    }
    let Some(int) = this.as_i32() else {
        return Value::EMPTY;
    };
    let mut buffer = [0; number_ops::INT_DIGITS];
    let text = number_ops::int_digits(int, radix, &mut buffer);
    Value::from_string(vm.heap.strings.intern_latin1(text))
}

#[inline(never)]
fn parse_int_short(vm: &mut Vm, first: Value, second: Value, count: usize) -> Value {
    let radix = if count < 2 || second.is_undefined() {
        0
    } else {
        let Some(radix) = second.as_i32() else {
            return Value::EMPTY;
        };
        radix
    };
    let Some(id) = first.as_string() else {
        return Value::EMPTY;
    };
    let number = vm
        .heap
        .strings
        .with_text(id, |text| number_ops::parse_int(text, radix));
    Value::from_number(number)
}

#[inline(always)]
fn string_slice(vm: &mut Vm, this: Value, first: Value, second: Value, count: usize) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let len = i64::from(vm.heap.strings.len(id));
    let raw_start = if count == 0 || first.is_undefined() {
        0
    } else {
        let Some(start) = first.as_i32() else {
            return Value::EMPTY;
        };
        i64::from(start)
    };
    let raw_end = if count < 2 || second.is_undefined() {
        len
    } else {
        let Some(end) = second.as_i32() else {
            return Value::EMPTY;
        };
        i64::from(end)
    };
    let start = if raw_start < 0 {
        (len + raw_start).max(0)
    } else {
        raw_start.min(len)
    };
    let end = if raw_end < 0 {
        (len + raw_end).max(0)
    } else {
        raw_end.min(len)
    };
    if end <= start {
        return Value::from_string(StringId::EMPTY);
    }
    let piece = vm
        .heap
        .strings
        .slice(id, start as u32, (end - start) as u32);
    Value::from_string(piece)
}
