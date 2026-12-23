// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::date::cache as date_cache;
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::builtins::typed_array::view::{buffer_info, buffer_is_immutable, view_parts};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::builtins::{date_math, math_ops, number_ops, string_ops};
use crate::heap::{FLAG_ERROR, FLAG_TRACE, ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::string::{StringArena, StringKind, Text};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::Vm;

use crate::vm::ops;

use super::{bool_value, number, weak_map_value};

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

#[inline(always)]
fn is_latin1_ws(byte: u8) -> bool {
    byte == b' ' || byte.wrapping_sub(0x09) <= 4 || byte == 0xA0
}

#[inline(always)]
fn flat_latin1(strings: &StringArena, id: StringId) -> Option<&[u8]> {
    if let Some(data) = strings.get(id) {
        return match &data.kind {
            StringKind::Ascii(text) => Some(text.as_bytes()),
            StringKind::Latin1(bytes) => Some(bytes),
            StringKind::Slice { .. } => match strings.text(id) {
                Some(Text::Latin1(bytes)) => Some(bytes),
                _ => None,
            },
            StringKind::Utf16(_) | StringKind::Rope { .. } => None,
        };
    }
    match strings.text(id) {
        Some(Text::Latin1(bytes)) => Some(bytes),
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

/// Fast path for `parseInt` / `Number.parseInt` on flat Latin-1 strings and safe numbers
/// with radix `undefined`, `0`, or `10`. Everything else returns `Value::EMPTY`.
#[inline(never)]
pub(super) fn parse_int(vm: &Vm, first: Value, second: Value) -> Value {
    let radix = if second.is_undefined() {
        0
    } else if let Some(r @ (0 | 10)) = second.as_i32() {
        r
    } else {
        return Value::EMPTY;
    };
    if let Some(id) = first.as_string() {
        let Some(bytes) = flat_latin1(&vm.heap.strings, id) else {
            return Value::EMPTY;
        };
        return parse_int_bytes(bytes, radix).unwrap_or(Value::EMPTY);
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

/// Fast path for `Number(x)` calls (never `new Number`) on primitives and flat Latin-1
/// decimal integers. Objects, symbols, bigints, floats, and prefixes return `Value::EMPTY`.
#[inline(never)]
pub(super) fn number_call(vm: &Vm, first: Value, count: usize) -> Value {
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

/// Fast path for `Object.prototype.toString` on primitives, common built-in kinds, plain
/// objects, and cached ASCII `Symbol.toStringTag` values; other cases return `Value::EMPTY`.
#[inline(never)]
pub(super) fn object_to_string(vm: &mut Vm, this: Value) -> Value {
    if this.is_undefined() {
        return Value::from_string(vm.heap.strings.literal_ascii(b"[object Undefined]"));
    }
    if this.is_null() {
        return Value::from_string(vm.heap.strings.literal_ascii(b"[object Null]"));
    }
    let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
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
    let default_bytes: &[u8] = match header.kind {
        ObjectKind::Array => b"[object Array]",
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => b"[object Function]",
        ObjectKind::RegExp => b"[object RegExp]",
        ObjectKind::Date => b"[object Date]",
        ObjectKind::Arguments => b"[object Arguments]",
        ObjectKind::Ordinary => {
            let Some(bytes) = ordinary_to_string_bytes(vm, id, header) else {
                return Value::EMPTY;
            };
            bytes
        }
        _ => return Value::EMPTY,
    };
    Value::from_string(vm.heap.strings.literal_ascii(default_bytes))
}
