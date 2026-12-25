// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::date::cache as date_cache;
use crate::builtins::regexp;
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::builtins::{date_math, math_ops, number_ops};
use crate::heap::{FLAG_ERROR, FLAG_TRACE, ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::string::{BUFFER_PARENT, JsStringData, StringArena, Text};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::exception;
use crate::vm::packed::Packed;
use crate::vm::Vm;

use super::{Native, Shortcut, number};

#[inline(always)]
fn case_swar_mask(word: u64, lo: u8, hi_plus_one: u8) -> u64 {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const ONES: u64 = 0x0101_0101_0101_0101;
    let ge_lo = (word | HIGH).wrapping_sub(u64::from(lo) * ONES);
    let ge_hi = (word | HIGH).wrapping_sub(u64::from(hi_plus_one) * ONES);
    ge_lo & !ge_hi & HIGH
}

/// Maps short inline ASCII strings in two SWAR `u64` words without `StringArena::text`,
/// byte loops, or stack-buffer copies; all other kinds fall back to full Unicode casing.
#[inline(never)]
pub(super) fn string_case(vm: &mut Vm, this: Value, to_upper: bool) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return this;
        }
        if !vm.try_charge_work(1) {
            return Value::EMPTY;
        }
        let b = (id.0 - 1) as u8;
        let mapped = if to_upper {
            b.to_ascii_uppercase()
        } else {
            b.to_ascii_lowercase()
        };
        return Value::from_string(StringId(u32::from(mapped) + 1));
    }
    let Some(data) = vm.heap.strings.get(id) else {
        return Value::EMPTY;
    };
    let Some((w0, w1, len)) = data.short_words() else {
        return Value::EMPTY;
    };
    if !vm.try_charge_work(u32::from(len)) {
        return Value::EMPTY;
    }
    let (lo, hi_plus_one) = if to_upper {
        (b'a', b'z' + 1)
    } else {
        (b'A', b'Z' + 1)
    };
    let m0 = case_swar_mask(w0, lo, hi_plus_one);
    let m1 = case_swar_mask(w1, lo, hi_plus_one);
    if (m0 | m1) == 0 {
        return this;
    }
    let out = vm
        .heap
        .strings
        .alloc_short_words(w0 ^ (m0 >> 2), w1 ^ (m1 >> 2), len);
    Value::from_string(out)
}
/// Flat text is read in place. Everything else, such as a rope that has to be joined first,
/// takes the way that knows all kinds of strings.
#[inline(always)]
pub(super) fn unit_at(vm: &mut Vm, id: StringId, index: i32) -> Option<u16> {
    let index = index as u32;
    if !id.is_gc_managed() {
        return (index == 0 && id.0 != 0).then(|| (id.0 - 1) as u16);
    }
    match vm.heap.strings.get(id) {
        Some(data) if data.ascii_bytes().is_some() => {
            let bytes = data.ascii_bytes()?;
            bytes.get(index as usize).copied().map(u16::from)
        }
        Some(JsStringData::Latin1 { bytes, .. }) => bytes.get(index as usize).map(|&b| b as u16),
        Some(JsStringData::Utf16 { units, .. }) => units.get(index as usize).copied(),
        Some(&JsStringData::Slice {
            parent, start, len, ..
        }) if parent.is_gc_managed() => unit_at_slice(vm, id, (parent, start, len), index),
        _ => super::unit_at_fallback(vm, id, index),
    }
}

#[inline(always)]
pub(super) fn unit_at_slice(
    vm: &mut Vm,
    id: StringId,
    (parent, start, len): (StringId, u32, u32),
    index: u32,
) -> Option<u16> {
    if index >= len {
        return None;
    }
    let at = (start + index) as usize;
    match vm.heap.strings.get(parent) {
        Some(data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })) => {
            data.ascii_bytes()?.get(at).copied().map(u16::from)
        }
        Some(JsStringData::Latin1 { bytes, .. }) => bytes.get(at).copied().map(u16::from),
        Some(JsStringData::Utf16 { units, .. }) => units.get(at).copied(),
        Some(&JsStringData::Slice {
            parent: p,
            start: s,
            ..
        }) if p == BUFFER_PARENT => vm.heap.strings.buffer_byte(s, at).map(u16::from),
        _ => super::unit_at_fallback(vm, id, index),
    }
}

#[inline(never)]
pub(super) fn string_replace(vm: &mut Vm, this: Value, search: Value, with: Value) -> Value {
    let Some(this) = this.as_string() else {
        return Value::EMPTY;
    };
    let Some(with) = with.as_string() else {
        return Value::EMPTY;
    };
    if let Some(search) = search.as_string() {
        let ids = [this, search, with];
        let Some((result, work)) =
            crate::builtins::string::replace::replace_first(&mut vm.heap.strings, ids)
        else {
            return Value::EMPTY;
        };
        if vm.charge_work(work).is_err() {
            return Value::EMPTY;
        }
        return Value::from_string(result);
    }
    if search.is_object() {
        return regexp::replace_literal_shortcut(vm, search, this, with);
    }
    Value::EMPTY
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
pub(super) fn extreme_f64(a: f64, b: f64, smaller: bool) -> Value {
    let pair = [a, b];
    number(if smaller {
        math_ops::min(&pair)
    } else {
        math_ops::max(&pair)
    })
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

#[inline(always)]
pub(super) fn split_shortcut(vm: &mut Vm, this: Value, first: Value, second: Value) -> Value {
    let Some(input) = this.as_string() else {
        return Value::EMPTY;
    };
    let Some(sep) = first.as_string() else {
        return Value::EMPTY;
    };
    let lim = if second.is_undefined() {
        u32::MAX
    } else {
        let Some(int) = second.as_i32() else {
            return Value::EMPTY;
        };
        int as u32
    };
    if lim == 0 {
        return Value::EMPTY;
    }
    crate::builtins::string::extra::split_cached(vm, input, sep, lim)
}

#[inline(never)]
pub(super) fn string_index_of_shortcut(
    vm: &mut Vm,
    argc: u8,
    this: Value,
    first: Value,
    second: Value,
) -> Value {
    let (Some(id), Some(search)) = (this.as_string(), first.as_string()) else {
        return Value::EMPTY;
    };
    let start = if argc <= 1 || second.is_undefined() {
        0usize
    } else if let Some(n) = second.as_i32() {
        let len = vm.heap.strings.len(id) as usize;
        (n.max(0) as usize).min(len)
    } else {
        return Value::EMPTY;
    };
    match crate::builtins::string::search_forward(vm, id, search, start) {
        Ok(found) => Value::from_i32(found.map_or(-1, |index| index as i32)),
        Err(_) => Value::EMPTY,
    }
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
    if shortcut.0 >= Shortcut::PROMISE_THEN.0 && shortcut.0 <= Shortcut::PROMISE_RESOLVE.0 {
        return crate::builtins::promise::call_shortcut(
            vm,
            host,
            shortcut.0 - Shortcut::PROMISE_THEN.0,
            this,
            first,
            second,
        );
    }
    if shortcut.0 >= Shortcut::JSON_PARSE.0 && shortcut.0 <= Shortcut::JSON_STRINGIFY.0 {
        return crate::builtins::json::json_shortcut(
            vm,
            shortcut == Shortcut::JSON_PARSE,
            argc,
            first,
        );
    }
    if shortcut == Shortcut::BIND {
        return crate::builtins::function::bind_plain_closure(
            vm, window, argc, this, first, second,
        )
        .to_bits();
    }
    if shortcut == Shortcut::OBJECT_ENTRIES {
        return first
            .as_object()
            .and_then(|id| crate::builtins::object::copy::entries_fast(vm, id))
            .unwrap_or(Value::EMPTY)
            .to_bits();
    }
    if shortcut == Shortcut::OBJECT_ASSIGN {
        if argc == 2
            && let (Some(dest), Some(from)) = (first.as_object(), second.as_object())
            && crate::builtins::object::copy::assign_empty_plain(vm, dest, from)
        {
            return first.to_bits();
        }
        return Value::EMPTY.to_bits();
    }
    if shortcut == Shortcut::OBJECT_DEFINE_PROPERTY {
        if argc >= 3
            && let Some(&desc) = vm.regs.get(window + 4)
        {
            return crate::builtins::object::descriptor::define_property_shortcut(
                vm, first, second, desc,
            )
            .to_bits();
        }
        return Value::EMPTY.to_bits();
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

#[inline(always)]
pub(super) fn regexp_packed(
    vm: &mut Vm,
    shortcut: Shortcut,
    this: Value,
    first: Value,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    let pcs = u64::from(instr_pc) | (u64::from(resume_pc) << 32);
    regexp_packed_inner(vm, shortcut, this, first, pcs)
}

#[inline(never)]
fn regexp_packed_inner(
    vm: &mut Vm,
    shortcut: Shortcut,
    this: Value,
    first: Value,
    pcs: u64,
) -> u64 {
    let is_test = shortcut != Shortcut::REGEXP_EXEC;
    regexp::exec_or_test_shortcut(vm, this, first, is_test, pcs)
}

#[cold]
#[inline(never)]
pub(crate) fn raise_regexp_error(vm: &mut Vm, pcs: u64, error: crate::error::JsError) -> u64 {
    let instr_pc = pcs as u32;
    let resume_pc = (pcs >> 32) as u32;
    super::super::store_pc(vm, resume_pc);
    Packed::from(exception::raise_error(vm, instr_pc, error)).to_bits()
}

#[inline]
pub(crate) fn fast_getter_kind(vm: &Vm, callee: ObjectId) -> u8 {
    match Native::find(vm, callee).map(|native| native.shortcut) {
        Some(Shortcut::DV_BYTE_LENGTH) => 2,
        Some(Shortcut::AB_BYTE_LENGTH | Shortcut::MAP_SIZE | Shortcut::SET_SIZE) => 1,
        _ => 0,
    }
}

#[inline(never)]
pub(crate) fn run_fast_getter(vm: &Vm, callee: ObjectId, id: ObjectId) -> Value {
    let Some(native) = Native::find(vm, callee) else {
        return Value::EMPTY;
    };
    match native.shortcut {
        Shortcut::DV_BYTE_LENGTH => super::data_view::dv_byte_length_id(vm, id),
        Shortcut::AB_BYTE_LENGTH => super::data_view::ab_byte_length_id(vm, id),
        Shortcut::MAP_SIZE => map_size_id(vm, id),
        Shortcut::SET_SIZE => set_size_id(vm, id),
        _ => Value::EMPTY,
    }
}

#[inline]
fn map_size_id(vm: &Vm, id: ObjectId) -> Value {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map {
        return Value::EMPTY;
    }
    if payload == 0 {
        return Value::ZERO;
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
    if payload == 0 {
        return Value::ZERO;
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
        Shortcut::DV_BYTE_LENGTH => super::data_view::dv_byte_length_id(vm, id),
        Shortcut::AB_BYTE_LENGTH => super::data_view::ab_byte_length_id(vm, id),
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
        Shortcut::STRING_SLICE => string_slice(vm, this, first, second, count),
        Shortcut::NUMBER_CALL => number_call(vm, first, count),
        Shortcut::BIGINT_CALL => super::shortcut::bigint_call(vm, count, first),
        Shortcut::OBJ_TO_STRING => object_to_string(vm, this),
        Shortcut::MAP_DELETE
        | Shortcut::SET_DELETE
        | Shortcut::MAP_CLEAR
        | Shortcut::SET_CLEAR
        | Shortcut::WEAK_SET_ADD => {
            super::shortcut::collection_extra_shortcut(vm, shortcut, this, first)
        }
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
        match data {
            data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
                let byte = data.ascii_bytes().and_then(|bytes| bytes.get(at as usize));
                return byte.map_or(Value::UNDEFINED, |&byte| Value::from_i32(i32::from(byte)));
            }
            JsStringData::Latin1 { bytes, .. } => {
                return bytes
                    .get(at as usize)
                    .map_or(Value::UNDEFINED, |&byte| Value::from_i32(i32::from(byte)));
            }
            JsStringData::Utf16 { units, .. } => {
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

#[inline(always)]
fn is_latin1_ws(byte: u8) -> bool {
    byte == b' ' || byte.wrapping_sub(0x09) <= 4 || byte == 0xA0
}

#[inline(always)]
fn flat_latin1(strings: &StringArena, id: StringId) -> Option<&[u8]> {
    let Some(data) = strings.get(id) else {
        return match strings.text(id) {
            Some(Text::Latin1(bytes)) => Some(bytes),
            _ => None,
        };
    };
    if let Some(bytes) = data.ascii_bytes() {
        return Some(bytes);
    }
    match data {
        JsStringData::Latin1 { bytes, .. } => Some(bytes),
        JsStringData::Slice { .. } => match strings.text(id) {
            Some(Text::Latin1(bytes)) => Some(bytes),
            _ => None,
        },
        _ => None,
    }
}

#[inline(always)]
fn pack_decimal(acc: u64, negative: bool) -> Value {
    if negative {
        if acc == 0 {
            return Value::from_f64(-0.0);
        }
        if acc <= 0x8000_0000 {
            return Value::from_i32(acc.wrapping_neg() as i32);
        }
        return Value::from_f64(-(acc as f64));
    }
    if acc <= i32::MAX as u64 {
        return Value::from_i32(acc as i32);
    }
    Value::from_f64(acc as f64)
}

/// Parses up to 15 decimal digits with optional leading JS whitespace and sign, stopping at
/// the first non-digit. Returns `None` for hex prefixes with radix 0 or longer digit runs.
#[inline(always)]
fn parse_int_bytes(bytes: &[u8], radix: i32) -> Option<Value> {
    let mut i = 0;
    let len = bytes.len();
    while i < len && is_latin1_ws(bytes[i]) {
        i += 1;
    }
    if i == len {
        return Some(Value::from_f64(f64::NAN));
    }
    let negative = match bytes[i] {
        b'-' => {
            i += 1;
            true
        }
        b'+' => {
            i += 1;
            false
        }
        _ => false,
    };
    if i == len {
        return Some(Value::from_f64(f64::NAN));
    }
    if radix == 0 && i + 1 < len && bytes[i] == b'0' && (bytes[i + 1] | 0x20) == b'x' {
        return None;
    }
    let first = bytes[i].wrapping_sub(b'0');
    if first > 9 {
        return Some(Value::from_f64(f64::NAN));
    }
    let mut acc = u64::from(first);
    let mut digits = 1usize;
    i += 1;
    while i < len {
        let digit = bytes[i].wrapping_sub(b'0');
        if digit > 9 {
            break;
        }
        digits += 1;
        if digits > 15 {
            return None;
        }
        acc = acc * 10 + u64::from(digit);
        i += 1;
    }
    Some(pack_decimal(acc, negative))
}

/// Parses a decimal integer string for `Number(text)` with optional JS whitespace at both
/// ends. Empty/blank text yields `+0`; floats, prefixes, and trailing junk return `None`.
#[inline(always)]
fn parse_number_bytes(bytes: &[u8]) -> Option<Value> {
    let mut i = 0;
    let len = bytes.len();
    while i < len && is_latin1_ws(bytes[i]) {
        i += 1;
    }
    if i == len {
        return Some(Value::from_i32(0));
    }
    let negative = match bytes[i] {
        b'-' => {
            i += 1;
            true
        }
        b'+' => {
            i += 1;
            false
        }
        _ => false,
    };
    if i == len {
        return None;
    }
    let first = bytes[i].wrapping_sub(b'0');
    if first > 9 {
        return None;
    }
    let mut acc = u64::from(first);
    let mut digits = 1usize;
    i += 1;
    while i < len {
        let digit = bytes[i].wrapping_sub(b'0');
        if digit > 9 {
            break;
        }
        digits += 1;
        if digits > 15 {
            return None;
        }
        acc = acc * 10 + u64::from(digit);
        i += 1;
    }
    while i < len && is_latin1_ws(bytes[i]) {
        i += 1;
    }
    if i != len {
        return None;
    }
    Some(pack_decimal(acc, negative))
}

#[inline(always)]
fn parse_ascii_digits(bytes: &[u8], radix: i32) -> Value {
    let Some(&b0) = bytes.first() else {
        return Value::EMPTY;
    };
    let d0 = b0.wrapping_sub(b'0');
    if d0 > 9 {
        return Value::EMPTY;
    }
    if radix == 0 && d0 == 0 && bytes.get(1).is_some_and(|&b| (b | 0x20) == b'x') {
        return Value::EMPTY;
    }
    let mut acc = u32::from(d0);
    let mut i = 1usize;
    while let Some(&b) = bytes.get(i) {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return Value::from_i32(acc as i32);
        }
        if i == 9 {
            return Value::EMPTY;
        }
        acc = acc * 10 + u32::from(d);
        i += 1;
    }
    Value::from_i32(acc as i32)
}

#[cold]
#[inline(never)]
fn parse_int_text_slow(vm: &mut Vm, id: StringId, radix: i32) -> Value {
    let number = vm
        .heap
        .strings
        .with_text(id, |text| number_ops::parse_int(text, radix));
    Value::from_number(number)
}

#[cold]
#[inline(never)]
fn parse_int_bytes_slow(vm: &mut Vm, id: StringId, radix: i32) -> Value {
    if let Some(bytes) = flat_latin1(&vm.heap.strings, id)
        && let Some(value) = parse_int_bytes(bytes, radix)
    {
        return value;
    }
    parse_int_text_slow(vm, id, radix)
}

#[cold]
#[inline(never)]
fn parse_int_non_string(first: Value, radix: i32) -> Value {
    if radix != 0 && radix != 10 {
        return Value::EMPTY;
    }
    if first.is_i32() {
        return first;
    }
    if first.is_f64() {
        let value = first.as_f64_unchecked();
        if value == 0.0 {
            return Value::from_i32(0);
        }
        if (1e-6..1e15).contains(&value.abs()) {
            return number(value.trunc());
        }
    }
    Value::EMPTY
}

/// Fast path for `parseInt` / `Number.parseInt` on decimal ASCII strings without
/// entering `extended_shortcut` or pulling `with_text` drop glue into the hot frame.
#[inline(never)]
pub(super) fn parse_int_shortcut(vm: &mut Vm, argc: u8, first: Value, second: Value) -> Value {
    let radix = if argc < 2 || second.is_undefined() {
        0
    } else {
        let Some(r) = second.as_i32() else {
            return Value::EMPTY;
        };
        r
    };
    let Some(id) = first.as_string() else {
        return parse_int_non_string(first, radix);
    };
    if radix != 0 && radix != 10 {
        return parse_int_text_slow(vm, id, radix);
    }
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return Value::from_f64(f64::NAN);
        }
        let d = ((id.0 - 1) as u8).wrapping_sub(b'0');
        return if d <= 9 {
            Value::from_i32(i32::from(d))
        } else {
            Value::from_f64(f64::NAN)
        };
    }
    if let Some(data) = vm.heap.strings.get(id)
        && let Some(bytes) = data.ascii_bytes()
    {
        let value = parse_ascii_digits(bytes, radix);
        if !value.is_empty() {
            return value;
        }
    }
    parse_int_bytes_slow(vm, id, radix)
}

/// Fast path for `Number(x)` calls (never `new Number`) on primitives and flat Latin-1
/// decimal integers. Objects, symbols, bigints, floats, and prefixes return `Value::EMPTY`.
#[inline(never)]
fn number_call(vm: &Vm, first: Value, count: usize) -> Value {
    if count == 0 {
        return Value::from_i32(0);
    }
    if first.is_number() {
        return first;
    }
    if let Some(flag) = first.as_bool() {
        return Value::from_i32(i32::from(flag));
    }
    if first.is_null() {
        return Value::from_i32(0);
    }
    if first.is_undefined() {
        return Value::from_f64(f64::NAN);
    }
    if let Some(id) = first.as_string() {
        let Some(bytes) = flat_latin1(&vm.heap.strings, id) else {
            return Value::EMPTY;
        };
        return parse_number_bytes(bytes).unwrap_or(Value::EMPTY);
    }
    Value::EMPTY
}

/// Reads a symbol property from `id` or its prototype chain using the prototype cache.
/// Returns `None` for proxies, host objects, accessors, or uncached exotic chains.
#[inline(always)]
fn read_symbol_tag(vm: &mut Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Option<Value> {
    if matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) || header.shape == ShapeId::PROXY
    {
        return None;
    }
    if !matches!(header.shape, ShapeId::EMPTY | ShapeId::DENSE_ARRAY)
        && let Some(entry) = crate::builtins::object::own_entry(vm, id, atom)
    {
        let plain = !entry.flags.is_accessor() && !entry.value.is_empty();
        return plain.then_some(entry.value);
    }
    let Some(proto) = header.proto else {
        return Some(Value::UNDEFINED);
    };
    let found = crate::vm::ic::inherited(vm, proto, atom);
    (!found.is_empty()).then_some(found)
}

/// Builds `[object <tag>]` via the literal cache without heap `String` formatting.
/// Longer or non-ASCII `Symbol.toStringTag` strings return `Value::EMPTY`.
#[inline(always)]
fn format_to_string_tag(vm: &mut Vm, raw: Value, default_bytes: &[u8]) -> Value {
    let Some(tag_id) = raw.as_string() else {
        return Value::from_string(vm.heap.strings.literal_ascii(default_bytes));
    };
    let mut buf = [0u8; 40];
    let len = {
        let Some(bytes) = flat_latin1(&vm.heap.strings, tag_id) else {
            return Value::EMPTY;
        };
        if bytes.len() > 30 || !bytes.is_ascii() {
            return Value::EMPTY;
        }
        buf[..8].copy_from_slice(b"[object ");
        buf[8..8 + bytes.len()].copy_from_slice(bytes);
        buf[8 + bytes.len()] = b']';
        9 + bytes.len()
    };
    Value::from_string(vm.heap.strings.literal_ascii(&buf[..len]))
}

const TAG_UNDEFINED: usize = 0;
const TAG_NULL: usize = 1;
const TAG_OBJECT: usize = 2;
const TAG_ARRAY: usize = 3;
const TAG_REGEXP: usize = 4;
const TAG_FUNCTION: usize = 5;
const TAG_STRING: usize = 6;
const TAG_NUMBER: usize = 7;
const TAG_BOOLEAN: usize = 8;
const TAG_DATE: usize = 9;
const TAG_ARGUMENTS: usize = 10;
const TAG_ERROR: usize = 11;

const TO_STRING_TAGS: [&[u8]; 12] = [
    b"[object Undefined]",
    b"[object Null]",
    b"[object Object]",
    b"[object Array]",
    b"[object RegExp]",
    b"[object Function]",
    b"[object String]",
    b"[object Number]",
    b"[object Boolean]",
    b"[object Date]",
    b"[object Arguments]",
    b"[object Error]",
];

#[inline(always)]
fn cached_to_string_tag(vm: &mut Vm, index: usize) -> Value {
    if let Some(value) = vm.to_string_tags[index] {
        return value;
    }
    fill_to_string_tag(vm, index)
}

#[cold]
#[inline(never)]
fn fill_to_string_tag(vm: &mut Vm, index: usize) -> Value {
    let id = vm.heap.strings.literal_ascii(TO_STRING_TAGS[index]);
    let value = Value::from_string(id);
    vm.to_string_tags[index] = Some(value);
    value
}

/// Returns the built-in `Object.prototype.toString` label for an `Ordinary` object when it
/// is neither a boxed wrapper, a stack-traced error subclass, nor an `arguments` object.
#[inline(always)]
fn ordinary_to_string_bytes(vm: &Vm, id: ObjectId, header: ObjHeader) -> Option<&'static [u8]> {
    if header.flags & FLAG_ERROR != 0 {
        return Some(b"[object Error]");
    }
    if header.shape == ShapeId::DICT || header.flags & FLAG_TRACE != 0 {
        return None;
    }
    let Some(proto) = header.proto else {
        return Some(b"[object Object]");
    };
    let object_proto = vm.intrinsics.object_proto?;
    if proto == object_proto {
        return (header.shape == ShapeId::EMPTY
            || crate::builtins::object::own_entry(vm, id, Atom::CALLEE).is_none())
        .then_some(b"[object Object]");
    }
    let plain_sub = Some(proto) != vm.intrinsics.error_proto
        && vm.heap.header(proto).proto == Some(object_proto);
    plain_sub.then_some(b"[object Object]")
}

/// Fast-paths tags for primitives and plain built-in objects when prototypes are clean.
/// Returns `Value::EMPTY` to fall through to the general `Symbol.toStringTag` lookup.
fn fast_object_to_string(vm: &mut Vm, this: Value) -> Value {
    if this.is_string() {
        return cached_to_string_tag(vm, TAG_STRING);
    }
    if this.is_number() {
        return cached_to_string_tag(vm, TAG_NUMBER);
    }
    if this.is_bool() {
        return cached_to_string_tag(vm, TAG_BOOLEAN);
    }
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let tag = match header.kind {
        ObjectKind::Ordinary => {
            let clean_proto = header.proto == vm.intrinsics.object_proto || header.proto.is_none();
            if header.flags & (FLAG_ERROR | FLAG_TRACE) != 0 || !clean_proto {
                return Value::EMPTY;
            }
            let shape = header.shape;
            if shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag_or_callee(shape))
            {
                TAG_OBJECT
            } else if shape == ShapeId::DICT && header.aux_u32 == 0 {
                let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
                let clean =
                    vm.heap.dicts.get_raw(header.aux).is_some_and(|d| {
                        d.get(tag_atom).is_none() && d.get(Atom::CALLEE).is_none()
                    });
                if !clean {
                    return Value::EMPTY;
                }
                TAG_OBJECT
            } else {
                return Value::EMPTY;
            }
        }
        ObjectKind::RegExp => {
            let shape = header.shape;
            let clean_shape = shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag(shape));
            let clean = header.proto == vm.intrinsics.regexp_proto && clean_shape;
            if !clean {
                return Value::EMPTY;
            }
            TAG_REGEXP
        }
        ObjectKind::Array => {
            let shape = header.shape;
            let clean_shape = shape == ShapeId::DENSE_ARRAY
                || shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag(shape));
            let clean = header.proto == vm.intrinsics.array_proto && clean_shape;
            if !clean {
                return Value::EMPTY;
            }
            TAG_ARRAY
        }
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => {
            let shape = header.shape;
            let clean_shape = shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag(shape));
            let clean = header.proto == vm.intrinsics.function_proto && clean_shape;
            if !clean {
                return Value::EMPTY;
            }
            TAG_FUNCTION
        }
        _ => return Value::EMPTY,
    };
    cached_to_string_tag(vm, tag)
}

/// Fast path for `Object.prototype.toString` on primitives, common built-in kinds, plain
/// objects, and cached ASCII `Symbol.toStringTag` values; other cases return `Value::EMPTY`.
#[inline(never)]
fn object_to_string(vm: &mut Vm, this: Value) -> Value {
    if this.is_undefined() {
        return cached_to_string_tag(vm, TAG_UNDEFINED);
    }
    if this.is_null() {
        return cached_to_string_tag(vm, TAG_NULL);
    }
    let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
    if crate::vm::name_lists::clean_to_string_protos(vm) {
        let fast = fast_object_to_string(vm, this);
        if !fast.is_empty() {
            return fast;
        }
    }
    let Some(id) = this.as_object() else {
        let (proto, default_bytes): (Option<ObjectId>, &[u8]) = if this.is_string() {
            (vm.intrinsics.string_proto, b"[object String]")
        } else if this.is_number() {
            (vm.intrinsics.number_proto, b"[object Number]")
        } else if this.is_bool() {
            (vm.intrinsics.boolean_proto, b"[object Boolean]")
        } else {
            return Value::EMPTY;
        };
        let Some(raw) = proto.and_then(|p| read_symbol_tag(vm, p, vm.heap.header(p), tag_atom))
        else {
            return Value::EMPTY;
        };
        return format_to_string_tag(vm, raw, default_bytes);
    };
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let Some(raw) = read_symbol_tag(vm, id, header, tag_atom) else {
        return Value::EMPTY;
    };
    if raw.is_string() {
        return format_to_string_tag(vm, raw, b"");
    }
    let tag = match header.kind {
        ObjectKind::Array => TAG_ARRAY,
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => TAG_FUNCTION,
        ObjectKind::RegExp => TAG_REGEXP,
        ObjectKind::Date => TAG_DATE,
        ObjectKind::Arguments => TAG_ARGUMENTS,
        ObjectKind::Ordinary => {
            let Some(bytes) = ordinary_to_string_bytes(vm, id, header) else {
                return Value::EMPTY;
            };
            if bytes == b"[object Error]" {
                TAG_ERROR
            } else {
                TAG_OBJECT
            }
        }
        _ => return Value::EMPTY,
    };
    cached_to_string_tag(vm, tag)
}
