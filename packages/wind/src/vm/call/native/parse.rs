// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::number_ops;
use crate::platform::math;
use crate::string::{JsStringData, StringArena, Text};
use crate::value::{StringId, Value};
use crate::vm::Vm;

use super::number;

#[inline(always)]
pub(super) fn is_latin1_ws(byte: u8) -> bool {
    byte == b' ' || byte.wrapping_sub(0x09) <= 4 || byte == 0xA0
}

#[inline(always)]
pub(super) fn flat_latin1(strings: &StringArena, id: StringId) -> Option<&[u8]> {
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

const POW10: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

/// Scans up to 15 decimal digits with optional sign, fraction, and Latin-1 whitespace.
/// Both `acc` (`< 2^53`) and `POW10[frac]` are exact in `f64`, giving one exact rounding.
#[inline(always)]
pub(super) fn scan_short_decimal(bytes: &[u8], prefix: bool) -> Option<Value> {
    let len = bytes.len();
    let mut i = 0usize;
    let negative = if let Some(&b0) = bytes.first()
        && b0.wrapping_sub(b'0') <= 9
    {
        false
    } else {
        while i < len && is_latin1_ws(bytes[i]) {
            i += 1;
        }
        if i == len {
            return Some(if prefix {
                Value::from_f64(f64::NAN)
            } else {
                Value::from_i32(0)
            });
        }
        let neg = match bytes[i] {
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
        neg
    };
    let mut acc = 0u64;
    let mut digits = 0usize;
    while i < len {
        let d = bytes[i].wrapping_sub(b'0');
        if d > 9 {
            break;
        }
        digits += 1;
        if digits > 15 {
            return None;
        }
        acc = acc * 10 + u64::from(d);
        i += 1;
    }
    if i == len {
        return (digits > 0).then(|| pack_decimal(acc, negative));
    }
    let mut frac = 0usize;
    if bytes[i] == b'.' {
        i += 1;
        while i < len {
            let d = bytes[i].wrapping_sub(b'0');
            if d > 9 {
                break;
            }
            digits += 1;
            if digits > 15 {
                return None;
            }
            acc = acc * 10 + u64::from(d);
            frac += 1;
            i += 1;
        }
    }
    if digits == 0 {
        return if prefix && bytes.get(i) != Some(&b'I') {
            Some(Value::from_f64(f64::NAN))
        } else {
            None
        };
    }
    if prefix {
        if i < len && (bytes[i] | 0x20) == b'e' {
            let mut exp = i + 1;
            if exp < len && (bytes[exp] == b'+' || bytes[exp] == b'-') {
                exp += 1;
            }
            if exp < len && bytes[exp].wrapping_sub(b'0') <= 9 {
                return None;
            }
        }
    } else {
        while i < len && is_latin1_ws(bytes[i]) {
            i += 1;
        }
        if i != len {
            return None;
        }
    }
    if frac == 0 {
        return Some(pack_decimal(acc, negative));
    }
    if acc == 0 {
        return Some(if negative {
            Value::from_f64(-0.0)
        } else {
            Value::from_i32(0)
        });
    }
    let mag = (acc as f64) / POW10[frac];
    Some(Value::from_number(if negative { -mag } else { mag }))
}

/// Parses static ASCII or flat Latin-1 text with `scan_short_decimal`.
/// Wide strings, ropes, exponents, and long digit runs return `None` for the full parser.
#[inline(always)]
fn parse_string_number(strings: &StringArena, id: StringId, prefix: bool) -> Option<Value> {
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return Some(if prefix {
                Value::from_f64(f64::NAN)
            } else {
                Value::from_i32(0)
            });
        }
        let b = (id.0 - 1) as u8;
        let d = b.wrapping_sub(b'0');
        if d <= 9 {
            return Some(Value::from_i32(i32::from(d)));
        }
        return Some(if !prefix && is_latin1_ws(b) {
            Value::from_i32(0)
        } else {
            Value::from_f64(f64::NAN)
        });
    }
    let bytes = flat_latin1(strings, id)?;
    scan_short_decimal(bytes, prefix)
}

/// Strict decimal fast path for unary `+` and `to_number`.
/// Outlining keeps the scanner out of their callers' stack frames.
#[inline(never)]
pub(in crate::vm) fn parse_string_number_strict(
    strings: &StringArena,
    id: StringId,
) -> Option<Value> {
    parse_string_number(strings, id, false)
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
    // Fall back to the builtin so its `RangeError` reaches the caller.
    match vm
        .heap
        .strings
        .try_with_text(id, |text| number_ops::parse_int(text, radix))
    {
        Ok(number) => Value::from_number(number),
        Err(_) => Value::EMPTY,
    }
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
            return number(math::trunc(value));
        }
    }
    Value::EMPTY
}

/// Pure zero-call `parseInt` fast path for `run_hot` on `i32` and flat decimal ASCII.
/// Leaves whitespace, signs, hex prefixes, other radices, and coercions to `parse_int_shortcut`.
#[inline(always)]
pub(super) fn parse_int_leaf(vm: &Vm, argc: u8, first: Value, second: Value) -> Value {
    let radix = if argc < 2 || second.is_undefined() {
        0
    } else {
        let Some(r) = second.as_i32() else {
            return Value::EMPTY;
        };
        r
    };
    if radix != 0 && radix != 10 {
        return Value::EMPTY;
    }
    if first.is_i32() {
        return first;
    }
    let Some(id) = first.as_string() else {
        return Value::EMPTY;
    };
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
    let Some(data) = vm.heap.strings.get(id) else {
        return Value::EMPTY;
    };
    let Some(bytes) = data.ascii_bytes() else {
        return Value::EMPTY;
    };
    parse_ascii_digits(bytes, radix)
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
pub(super) fn number_call(vm: &mut Vm, first: Value, count: usize) -> Value {
    if count == 0 {
        return Value::from_i32(0);
    }
    if first.is_number() {
        return first;
    }
    if let Some(id) = first.as_string() {
        return parse_string_number(&vm.heap.strings, id, false).unwrap_or(Value::EMPTY);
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
    if first.is_object() {
        return crate::vm::ops::date_time_number_fast(vm, first)
            .map_or(Value::EMPTY, Value::from_number);
    }
    Value::EMPTY
}

/// Fast path for `parseFloat(x)` and `Number.parseFloat(x)` without entering a builtin frame.
/// Handles numbers, nullish/booleans, and flat Latin-1 short decimals; others fall back.
#[inline(never)]
pub(super) fn parse_float_call(vm: &mut Vm, first: Value, count: usize) -> Value {
    if count == 0 {
        return Value::from_f64(f64::NAN);
    }
    if let Some(id) = first.as_string() {
        return parse_string_number(&vm.heap.strings, id, true).unwrap_or(Value::EMPTY);
    }
    if first.is_i32() {
        return first;
    }
    if first.is_f64() {
        return Value::from_number(first.as_f64_unchecked() + 0.0);
    }
    if first.is_null() || first.is_undefined() || first.is_bool() {
        return Value::from_f64(f64::NAN);
    }
    Value::EMPTY
}
