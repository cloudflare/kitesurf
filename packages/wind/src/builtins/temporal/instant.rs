// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.Instant` plus shared epoch, ISO 8601, duration, rounding, and
//! formatting helpers for the time-zone layer.

use num_bigint::{BigInt, Sign};

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::builtins::object::{
    add_accessor, add_method, define_data, get_global, is_callable, own_entry, set_function_meta,
};
use crate::builtins::proxy::is_constructor_value;
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, construct_value_inner, get_property};

use super::super::{
    R, alloc_proto, arg, err, fresh_object, set_prop, sval, to_num, to_text, with_roots,
};

#[rustfmt::skip]
mod imp {
use super::*;

pub(crate) const MAX_EPOCH_NS: i128 = 8_640_000_000_000_000_000_000;
pub(crate) const NS_PER_MS: i128 = 1_000_000; pub(crate) const NS_PER_SEC: i128 = 1_000_000_000;
pub(crate) const NS_PER_MIN: i128 = 60 * NS_PER_SEC; pub(crate) const NS_PER_HOUR: i128 = 3_600 * NS_PER_SEC;
pub(crate) const NS_PER_DAY: i128 = 86_400 * NS_PER_SEC;
pub(crate) const HIDDEN_MARK: u32 = 16; pub(crate) const HIDDEN_EPOCH_NS: u32 = 17;
pub(crate) const HIDDEN_TIME_ZONE: u32 = 18; pub(crate) const HIDDEN_CALENDAR: u32 = 19;
pub(crate) const HIDDEN_INSTANT_PROTO: u32 = 20;
const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

pub(crate) fn range_error(message: &str) -> JsError { err(ErrorKind::RangeError, message) }
pub(crate) fn type_error(message: &str) -> JsError { err(ErrorKind::TypeError, message) }
pub(crate) fn hidden_atom(slot: u32) -> Atom { Atom::from_symbol(SymbolId(slot)) }
pub(crate) fn get_hidden(vm: &Vm, id: ObjectId, slot: u32) -> Value { own_entry(vm, id, hidden_atom(slot)).map_or(Value::UNDEFINED, |entry| entry.value) }
pub(crate) fn set_hidden(vm: &mut Vm, id: ObjectId, slot: u32, value: Value) { let _ = define_data(vm, id, hidden_atom(slot), value, PropertyFlags::NONE); }
pub(crate) fn is_marked(vm: &Vm, id: ObjectId) -> bool { get_hidden(vm, id, HIDDEN_MARK) == Value::from_i32(1) }
pub(crate) fn get_field(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, name: &str) -> R<Value> {
    let atom = vm.atoms.intern(name); get_property(vm, host, target, atom)
}
pub(crate) fn to_int_trunc(vm: &mut Vm, value: Value, message: &str) -> R<i64> {
    let number = to_num(vm, value)?;
    if !number.is_finite() || number.abs() > 1e15 { return Err(range_error(message)); }
    Ok(number.trunc() as i64)
}
fn to_int_exact(vm: &mut Vm, value: Value, message: &str) -> R<i64> {
    let number = to_num(vm, value)?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 1e15 { return Err(range_error(message)); }
    Ok(number as i64)
}
pub(crate) fn bigint_to_i128(big: &BigInt) -> Option<i128> {
    let (sign, digits) = big.to_u64_digits();
    if digits.len() > 2 { return None; }
    let magnitude = u128::from(digits.first().copied().unwrap_or(0)) | (u128::from(digits.get(1).copied().unwrap_or(0)) << 64);
    match sign { Sign::Minus => Some((magnitude as i128).wrapping_neg()), Sign::Plus => i128::try_from(magnitude).ok(), Sign::NoSign => Some(0) }
}
pub(crate) fn alloc_epoch_ns(vm: &mut Vm, ns: i128) -> Value { Value::from_bigint(vm.heap.alloc_bigint(BigInt::from(ns))) }
pub(crate) fn check_epoch_ns(ns: i128) -> R<i128> {
    if ns.abs() > MAX_EPOCH_NS { return Err(range_error("epoch nanoseconds are out of range")); }
    Ok(ns)
}
fn ordinary_to_primitive_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Value> {
    for name in ["valueOf", "toString"] {
        let atom = vm.atoms.intern(name);
        let method = get_property(vm, host, value, atom)?;
        if !is_callable(vm, method) { continue; }
        let result = vm.call_value(method, value, &[], host)?;
        if !result.is_object() { return Ok(result); }
    }
    Err(type_error("cannot convert object to primitive value"))
}
pub(crate) fn to_bigint(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, message: &str) -> R<BigInt> {
    if let Some(id) = value.as_bigint() { return vm.heap.bigint(id).cloned().ok_or_else(|| type_error(message)); }
    if let Some(flag) = value.as_bool() { return Ok(BigInt::from(if flag { 1 } else { 0 })); }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return bigint_ops::from_str_ecma(&text).ok_or_else(|| err(ErrorKind::SyntaxError, "invalid BigInt string"));
    }
    if value.is_object() { let primitive = ordinary_to_primitive_number(vm, host, value)?; return to_bigint(vm, host, primitive, message); }
    Err(type_error(message))
}
fn is_leap_year(year: i64) -> bool { year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) }
pub(crate) fn days_in_month(year: i64, month: i64) -> i64 {
    match month { 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, 4 | 6 | 9 | 11 => 30, 2 if is_leap_year(year) => 29, 2 => 28, _ => 0 }
}
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400); let yoe = y.rem_euclid(400);
    let shifted = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * shifted + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097); let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month, day)
}
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LocalParts { pub year: i64, pub month: i64, pub day: i64, pub hour: i64, pub minute: i64, pub second: i64, pub nano: i64 }
impl LocalParts {
    pub(crate) fn date_days(self) -> i64 { days_from_civil(self.year, self.month, self.day) }
    pub(crate) fn time_ns(self) -> i128 { i128::from(self.hour) * NS_PER_HOUR + i128::from(self.minute) * NS_PER_MIN + i128::from(self.second) * NS_PER_SEC + i128::from(self.nano) }
    pub(crate) fn local_ns(self) -> i128 { i128::from(self.date_days()) * NS_PER_DAY + self.time_ns() }
}
pub(crate) fn local_parts(epoch_ns: i128, offset_ns: i128) -> LocalParts {
    let local = epoch_ns + offset_ns;
    let rem = local.rem_euclid(NS_PER_DAY);
    let (year, month, day) = civil_from_days(local.div_euclid(NS_PER_DAY) as i64);
    LocalParts { year, month, day, hour: (rem / NS_PER_HOUR) as i64, minute: ((rem % NS_PER_HOUR) / NS_PER_MIN) as i64, second: ((rem % NS_PER_MIN) / NS_PER_SEC) as i64, nano: (rem % NS_PER_SEC) as i64 }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Frac { Auto, Digits(u32) }
pub(crate) fn format_offset_seconds(secs: i64) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let total = secs.unsigned_abs();
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    if seconds == 0 { format!("{sign}{hours:02}:{minutes:02}") } else { format!("{sign}{hours:02}:{minutes:02}:{seconds:02}") }
}
fn format_year(year: i64) -> String {
    if (0..=9999).contains(&year) { format!("{year:04}") } else if year < 0 { format!("-{:06}", year.abs()) } else { format!("+{year:06}") }
}
fn format_fraction(nano: i64, frac: Frac) -> String {
    match frac {
        Frac::Auto if nano == 0 => String::new(),
        Frac::Auto if nano % 1_000_000 == 0 => format!(".{:03}", nano / 1_000_000),
        Frac::Auto if nano % 1_000 == 0 => format!(".{:06}", nano / 1_000),
        Frac::Auto => format!(".{nano:09}"), Frac::Digits(0) => String::new(),
        Frac::Digits(digits) => format!(".{:0width$}", i128::from(nano) / 10i128.pow(9 - digits.min(9)), width = digits as usize),
    }
}
pub(crate) fn format_local_iso(epoch_ns: i128, offset_ns: i128, frac: Frac) -> String {
    let p = local_parts(epoch_ns, offset_ns);
    format!("{}-{:02}-{:02}T{:02}:{:02}:{:02}{}", format_year(p.year), p.month, p.day, p.hour, p.minute, p.second, format_fraction(p.nano, frac))
}
pub(crate) fn parse_offset_seconds(text: &str) -> Option<i64> {
    let mut index = 0usize;
    let value = parse_offset_at(text.as_bytes(), &mut index)?;
    if index == text.len() { Some(value) } else { None }
}
pub(crate) struct ParsedIso {
    pub year: i64, pub month: i64, pub day: i64, pub hour: i64, pub minute: i64, pub second: i64,
    pub nanosecond: i64, pub offset_seconds: Option<i64>, pub time_zone: Option<String>, pub calendar: Option<String>,
}
impl ParsedIso {
    pub(crate) fn local_ns(&self) -> i128 {
        i128::from(days_from_civil(self.year, self.month, self.day)) * NS_PER_DAY + i128::from(self.hour) * NS_PER_HOUR
            + i128::from(self.minute) * NS_PER_MIN + i128::from(self.second) * NS_PER_SEC + i128::from(self.nanosecond)
    }
    pub(crate) fn epoch_ns_with_offset(&self, offset_seconds: i64) -> R<i128> { check_epoch_ns(self.local_ns() - i128::from(offset_seconds) * NS_PER_SEC) }
}
fn parse_digits(bytes: &[u8], index: &mut usize, count: usize) -> Option<i64> {
    let slice = bytes.get(*index..*index + count)?;
    let mut value = 0i64;
    for &byte in slice { if !byte.is_ascii_digit() { return None; } value = value * 10 + i64::from(byte - b'0'); }
    *index += count;
    Some(value)
}
fn parse_year(bytes: &[u8], index: &mut usize) -> Option<i64> {
    if matches!(bytes.get(*index), Some(b'+' | b'-')) {
        let negative = bytes[*index] == b'-'; *index += 1;
        let value = parse_digits(bytes, index, 6)?;
        return Some(if negative { -value } else { value });
    }
    parse_digits(bytes, index, 4)
}
fn parse_time(bytes: &[u8], index: &mut usize) -> Option<(i64, i64, i64, i64)> {
    let hour = parse_digits(bytes, index, 2)?;
    if bytes.get(*index) != Some(&b':') { return None; }
    *index += 1;
    let minute = parse_digits(bytes, index, 2)?;
    let mut second = 0i64;
    if bytes.get(*index) == Some(&b':') { *index += 1; second = parse_digits(bytes, index, 2)?; }
    let mut nano = 0i64;
    if matches!(bytes.get(*index), Some(b'.' | b',')) {
        *index += 1; let start = *index;
        while matches!(bytes.get(*index), Some(b'0'..=b'9')) { *index += 1; }
        let len = *index - start;
        if len == 0 || len > 9 { return None; }
        let mut pos = start;
        nano = parse_digits(bytes, &mut pos, len)? * 10i64.pow(9 - len as u32);
    }
    Some((hour, minute, second, nano))
}
fn parse_iso_date(bytes: &[u8], index: &mut usize) -> Option<(i64, i64, i64)> {
    let year = parse_year(bytes, index)?;
    if bytes.get(*index) != Some(&b'-') { return None; }
    *index += 1;
    let month = parse_digits(bytes, index, 2)?;
    if bytes.get(*index) != Some(&b'-') { return None; }
    *index += 1;
    Some((year, month, parse_digits(bytes, index, 2)?))
}
fn two_digits(slice: &[u8]) -> Option<i64> {
    let first = *slice.first()?; let second = *slice.get(1)?;
    if !first.is_ascii_digit() || !second.is_ascii_digit() { return None; }
    Some(i64::from(first - b'0') * 10 + i64::from(second - b'0'))
}
fn parse_offset_at(bytes: &[u8], index: &mut usize) -> Option<i64> {
    let slice = bytes.get(*index..)?;
    let sign = match slice.first() { Some(b'+') => 1i64, Some(b'-') => -1i64, _ => return None };
    if slice.len() < 6 || slice[3] != b':' { return None; }
    let hours = two_digits(slice.get(1..3)?)?;
    let minutes = two_digits(slice.get(4..6)?)?;
    let mut len = 6; let mut seconds = 0i64;
    if slice.len() > 6 {
        if slice[6] == b':' {
            if slice.len() < 9 { return None; }
            seconds = two_digits(slice.get(7..9)?)?; len = 9;
        } else if slice[6] != b'[' { return None; }
    }
    if hours > 23 || minutes > 59 || seconds > 59 { return None; }
    *index += len;
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}
fn parse_annotations(bytes: &[u8], index: &mut usize, time_zone: &mut Option<String>, calendar: &mut Option<String>) -> Option<()> {
    while *index < bytes.len() {
        if bytes[*index] != b'[' { return None; }
        let end = bytes[*index..].iter().position(|&byte| byte == b']')? + *index;
        let raw = std::str::from_utf8(&bytes[*index + 1..end]).ok()?;
        let content = raw.strip_prefix('!').unwrap_or(raw);
        *index = end + 1;
        if let Some(value) = content.strip_prefix("u-ca=") {
            if calendar.is_some() || value.is_empty() { return None; }
            *calendar = Some(value.to_owned());
        } else {
            if time_zone.is_some() || content.is_empty() { return None; }
            *time_zone = Some(content.to_owned());
        }
    }
    Some(())
}
pub(crate) fn parse_iso_text(text: &str) -> R<ParsedIso> {
    let bytes = text.as_bytes(); let mut index = 0usize;
    let missing = || range_error("invalid ISO 8601 date-time string");
    let (year, month, day) = parse_iso_date(bytes, &mut index).ok_or_else(missing)?;
    let (mut hour, mut minute, mut second, mut nanosecond) = (0i64, 0i64, 0i64, 0i64);
    if matches!(bytes.get(index), Some(b'T' | b't' | b' ')) {
        index += 1;
        (hour, minute, second, nanosecond) = parse_time(bytes, &mut index).ok_or_else(missing)?;
    }
    let offset_seconds = if matches!(bytes.get(index), Some(b'Z' | b'z')) { index += 1; Some(0) }
        else if matches!(bytes.get(index), Some(b'+' | b'-')) { Some(parse_offset_at(bytes, &mut index).ok_or_else(missing)?) }
        else { None };
    let (mut time_zone, mut calendar) = (None, None);
    parse_annotations(bytes, &mut index, &mut time_zone, &mut calendar).ok_or_else(missing)?;
    if index != bytes.len() || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day)
        || !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=59).contains(&second)
    { return Err(missing()); }
    Ok(ParsedIso { year, month, day, hour, minute, second, nanosecond, offset_seconds, time_zone, calendar })
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DurationParts {
    pub years: i128, pub months: i128, pub weeks: i128, pub days: i128, pub hours: i128, pub minutes: i128,
    pub seconds: i128, pub milliseconds: i128, pub microseconds: i128, pub nanoseconds: i128,
}
impl DurationParts {
    pub(crate) fn negated(self) -> Self {
        Self { years: -self.years, months: -self.months, weeks: -self.weeks, days: -self.days, hours: -self.hours, minutes: -self.minutes,
            seconds: -self.seconds, milliseconds: -self.milliseconds, microseconds: -self.microseconds, nanoseconds: -self.nanoseconds }
    }
}
pub(crate) fn duration_time_ns(parts: DurationParts) -> R<i128> {
    let mut total = parts.nanoseconds;
    for (value, scale) in [(parts.microseconds, 1_000i128), (parts.milliseconds, NS_PER_MS), (parts.seconds, NS_PER_SEC), (parts.minutes, NS_PER_MIN), (parts.hours, NS_PER_HOUR)] {
        let term = value.checked_mul(scale).ok_or_else(|| range_error("duration is out of range"))?;
        total = total.checked_add(term).ok_or_else(|| range_error("duration is out of range"))?;
    }
    Ok(total)
}
fn parse_duration_number(text: &str) -> Option<(i128, i128, u32)> {
    let (whole, fraction) = match text.split_once(['.', ',']) { Some((w, f)) => (w, Some(f)), None => (text, None) };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let value = whole.parse::<i128>().ok()?;
    let Some(fraction) = fraction else { return Some((value, 0, 0)); };
    if fraction.is_empty() || fraction.len() > 18 || !fraction.bytes().all(|b| b.is_ascii_digit()) { return None; }
    Some((value, fraction.parse::<i128>().ok()?, fraction.len() as u32))
}
fn split_fraction_ns(parts: &mut DurationParts, total_ns: i128) {
    let mut rest = total_ns;
    parts.minutes += rest / NS_PER_MIN; rest %= NS_PER_MIN;
    parts.seconds += rest / NS_PER_SEC; rest %= NS_PER_SEC;
    parts.milliseconds += rest / NS_PER_MS; rest %= NS_PER_MS;
    parts.microseconds += rest / 1_000; parts.nanoseconds += rest % 1_000;
}
fn parse_duration_text(text: &str) -> R<DurationParts> {
    let bad = || range_error("invalid ISO 8601 duration string");
    let (negative, body) = if let Some(rest) = text.strip_prefix('-') { (true, rest) }
        else if let Some(rest) = text.strip_prefix('+') { (false, rest) } else { (false, text) };
    let mut rest = body.strip_prefix('P').ok_or_else(bad)?;
    let mut parts = DurationParts::default();
    let mut in_time = false;
    let mut saw_component = false;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('T') {
            if in_time || after.is_empty() { return Err(bad()); }
            in_time = true; rest = after; continue;
        }
        let end = rest.find(|ch: char| !ch.is_ascii_digit() && ch != '.' && ch != ',').unwrap_or(rest.len());
        let (number_text, after_number) = rest.split_at(end);
        let designator = after_number.as_bytes().first().copied().ok_or_else(bad)?;
        rest = &after_number[1..];
        let (value, fraction, scale) = parse_duration_number(number_text).ok_or_else(bad)?;
        saw_component = true;
        let unit_ns: Option<i128> = match (in_time, designator) {
            (false, b'D') => Some(NS_PER_DAY), (true, b'H') => Some(NS_PER_HOUR), (true, b'M') => Some(NS_PER_MIN), (true, b'S') => Some(NS_PER_SEC),
            (false, b'Y' | b'M' | b'W') if fraction == 0 => None, _ => return Err(bad()),
        };
        let fraction_ns = unit_ns.map(|unit| unit.saturating_mul(fraction) / 10i128.pow(scale));
        match (in_time, designator) {
            (false, b'Y') => parts.years = value, (false, b'M') => parts.months = value, (false, b'W') => parts.weeks = value,
            (false, b'D') => parts.days = value, (true, b'H') => parts.hours = value, (true, b'M') => parts.minutes = value,
            _ => parts.seconds = value,
        }
        if let Some(ns) = fraction_ns { split_fraction_ns(&mut parts, ns); }
    }
    if !saw_component { return Err(bad()); }
    Ok(if negative { parts.negated() } else { parts })
}
pub(crate) fn duration_from_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<DurationParts> {
    if let Some(id) = value.as_string() { let text = vm.heap.strings.to_rust_string_lossy(id); return parse_duration_text(&text); }
    if !value.is_object() { return Err(type_error("duration must be a string or object")); }
    let names = ["years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds", "nanoseconds"];
    let mut f = [0i128; 10];
    for (field, name) in f.iter_mut().zip(names) {
        let raw = get_field(vm, host, value, name)?;
        if !raw.is_undefined() { *field = i128::from(to_int_exact(vm, raw, "duration fields must be integers")?); }
    }
    Ok(DurationParts { years: f[0], months: f[1], weeks: f[2], days: f[3], hours: f[4], minutes: f[5], seconds: f[6], milliseconds: f[7], microseconds: f[8], nanoseconds: f[9] })
}
pub(crate) fn temporal_constructor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> R<Option<Value>> {
    let Some(temporal) = get_global(vm, "Temporal") else { return Ok(None); };
    if !temporal.is_object() { return Ok(None); }
    let value = get_field(vm, host, temporal, name)?;
    Ok(if value.is_object() && is_constructor_value(vm, value) { Some(value) } else { None })
}
pub(crate) fn duration_to_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, parts: DurationParts) -> R<Value> {
    with_roots(vm, |vm| {
        let fields = [parts.years, parts.months, parts.weeks, parts.days, parts.hours, parts.minutes, parts.seconds, parts.milliseconds, parts.microseconds, parts.nanoseconds];
        let mut args = [Value::UNDEFINED; 10];
        for (slot, value) in args.iter_mut().zip(fields) { *slot = Value::from_number(value as f64); vm.root_temp(*slot); }
        if let Some(ctor) = temporal_constructor(vm, host, "Duration")? { vm.root_temp(ctor); return construct_value_inner(vm, host, ctor, &args); }
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let object = Value::from_object(id);
        vm.root_temp(object);
        let names = ["years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds", "nanoseconds"];
        for (name, value) in names.iter().zip(args) { set_prop(vm, host, object, name, value); }
        Ok(object)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Unit { Nanosecond, Microsecond, Millisecond, Second, Minute, Hour, Day, Week, Month, Year }
impl Unit {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "nanosecond" | "nanoseconds" => Self::Nanosecond, "microsecond" | "microseconds" => Self::Microsecond,
            "millisecond" | "milliseconds" => Self::Millisecond, "second" | "seconds" => Self::Second,
            "minute" | "minutes" => Self::Minute, "hour" | "hours" => Self::Hour, "day" | "days" => Self::Day,
            "week" | "weeks" => Self::Week, "month" | "months" => Self::Month, "year" | "years" => Self::Year, _ => return None,
        })
    }
    pub(crate) fn time_ns(self) -> Option<i128> {
        Some(match self { Self::Nanosecond => 1, Self::Microsecond => 1_000, Self::Millisecond => NS_PER_MS, Self::Second => NS_PER_SEC,
            Self::Minute => NS_PER_MIN, Self::Hour => NS_PER_HOUR, Self::Day => NS_PER_DAY, Self::Week | Self::Month | Self::Year => return None })
    }
    pub(crate) fn precision_digits(self) -> u32 {
        match self { Self::Millisecond => 3, Self::Microsecond => 6, Self::Nanosecond => 9, _ => 0 }
    }
    fn smaller(self) -> Option<Self> {
        Some(match self { Self::Year => Self::Month, Self::Month => Self::Week, Self::Week => Self::Day, Self::Day => Self::Hour,
            Self::Hour => Self::Minute, Self::Minute => Self::Second, Self::Second => Self::Millisecond,
            Self::Millisecond => Self::Microsecond, Self::Microsecond => Self::Nanosecond, Self::Nanosecond => return None })
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoundMode { Ceil, Floor, Expand, Trunc, HalfCeil, HalfFloor, HalfExpand, HalfTrunc, HalfEven }
impl RoundMode {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text { "ceil" => Self::Ceil, "floor" => Self::Floor, "expand" => Self::Expand, "trunc" => Self::Trunc,
            "halfCeil" => Self::HalfCeil, "halfFloor" => Self::HalfFloor, "halfExpand" => Self::HalfExpand,
            "halfTrunc" => Self::HalfTrunc, "halfEven" => Self::HalfEven, _ => return None })
    }
}
pub(crate) fn validate_increment(unit: Unit, increment: i64) -> R<i64> {
    let maximum = match unit { Unit::Hour => 24, Unit::Minute | Unit::Second => 60,
        Unit::Millisecond | Unit::Microsecond | Unit::Nanosecond => 1000, Unit::Day | Unit::Week | Unit::Month | Unit::Year => 1 };
    if increment < 1 || increment > maximum || maximum % increment != 0 { return Err(range_error("roundingIncrement is out of range")); }
    Ok(increment)
}
pub(crate) fn round_increment(value: i128, increment: i128, mode: RoundMode) -> i128 {
    if increment <= 1 || value == 0 { return value; }
    let quotient = value.div_euclid(increment);
    let remainder = value.rem_euclid(increment);
    if remainder == 0 { return value; }
    let (lower, upper) = (quotient * increment, (quotient + 1) * increment);
    let negative = value < 0;
    let twice = remainder * 2;
    let take_upper = match mode {
        RoundMode::Floor => false, RoundMode::Ceil => true, RoundMode::Trunc => negative, RoundMode::Expand => !negative,
        RoundMode::HalfFloor => twice > increment, RoundMode::HalfCeil => twice >= increment,
        RoundMode::HalfTrunc => twice > increment || (twice == increment && negative),
        RoundMode::HalfExpand => twice > increment || (twice == increment && !negative),
        RoundMode::HalfEven => twice > increment || (twice == increment && quotient % 2 != 0),
    };
    if take_upper { upper } else { lower }
}
fn assign_unit(parts: &mut DurationParts, unit: Unit, value: i128) {
    match unit { Unit::Hour => parts.hours = value, Unit::Minute => parts.minutes = value, Unit::Second => parts.seconds = value,
        Unit::Millisecond => parts.milliseconds = value, Unit::Microsecond => parts.microseconds = value,
        Unit::Nanosecond => parts.nanoseconds = value, Unit::Day | Unit::Week | Unit::Month | Unit::Year => {} }
}
pub(crate) fn balance_time_duration(ns: i128, largest: Unit, smallest: Unit) -> DurationParts {
    let negative = ns < 0;
    let mut rest = ns.abs();
    let mut parts = DurationParts::default();
    let mut unit = largest;
    while let Some(scale) = unit.time_ns() {
        let value = rest / scale;
        if unit == smallest { assign_unit(&mut parts, unit, value); break; }
        rest %= scale;
        assign_unit(&mut parts, unit, value);
        let Some(next) = unit.smaller() else { break; };
        unit = next;
    }
    if negative { parts.negated() } else { parts }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RoundOptions { pub unit: Unit, pub increment: i64, pub mode: RoundMode }
pub(crate) fn parse_round_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, default_mode: RoundMode) -> R<RoundOptions> {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let unit = Unit::parse(&text).ok_or_else(|| range_error("invalid smallestUnit"))?;
        return Ok(RoundOptions { unit, increment: 1, mode: default_mode });
    }
    if !value.is_object() { return Err(type_error("options must be an object or smallestUnit string")); }
    let unit_raw = get_field(vm, host, value, "smallestUnit")?;
    if unit_raw.is_undefined() { return Err(range_error("smallestUnit is required")); }
    let unit = Unit::parse(&to_text(vm, unit_raw)?).ok_or_else(|| range_error("invalid smallestUnit"))?;
    let mode_raw = get_field(vm, host, value, "roundingMode")?;
    let mode = if mode_raw.is_undefined() { default_mode } else { RoundMode::parse(&to_text(vm, mode_raw)?).ok_or_else(|| range_error("invalid roundingMode"))? };
    let inc_raw = get_field(vm, host, value, "roundingIncrement")?;
    let increment = if inc_raw.is_undefined() { 1 } else { validate_increment(unit, to_int_exact(vm, inc_raw, "roundingIncrement must be an integer")?)? };
    Ok(RoundOptions { unit, increment, mode })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DiffOptions { pub largest: Unit, pub smallest: Unit, pub increment: i64, pub mode: RoundMode }
pub(crate) fn parse_difference_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, default_largest: Unit) -> R<DiffOptions> {
    if value.is_undefined() { return Ok(DiffOptions { largest: default_largest, smallest: Unit::Nanosecond, increment: 1, mode: RoundMode::Trunc }); }
    if !value.is_object() { return Err(type_error("options must be an object")); }
    let largest_raw = get_field(vm, host, value, "largestUnit")?;
    let largest = if largest_raw.is_undefined() { default_largest } else {
        let text = to_text(vm, largest_raw)?;
        if text == "auto" { default_largest } else { Unit::parse(&text).ok_or_else(|| range_error("invalid largestUnit"))? }
    };
    let smallest_raw = get_field(vm, host, value, "smallestUnit")?;
    let smallest = if smallest_raw.is_undefined() { Unit::Nanosecond } else { Unit::parse(&to_text(vm, smallest_raw)?).ok_or_else(|| range_error("invalid smallestUnit"))? };
    let mode_raw = get_field(vm, host, value, "roundingMode")?;
    let mode = if mode_raw.is_undefined() { RoundMode::Trunc } else { RoundMode::parse(&to_text(vm, mode_raw)?).ok_or_else(|| range_error("invalid roundingMode"))? };
    let inc_raw = get_field(vm, host, value, "roundingIncrement")?;
    let increment = if inc_raw.is_undefined() { 1 } else { to_int_exact(vm, inc_raw, "roundingIncrement must be an integer")? };
    if largest < smallest { return Err(range_error("largestUnit must not be smaller than smallestUnit")); }
    Ok(DiffOptions { largest, smallest, increment, mode })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FormatOptions { pub frac: Frac, pub round_ns: i128, pub mode: RoundMode }
pub(crate) fn parse_format_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, default_mode: RoundMode) -> R<FormatOptions> {
    if value.is_undefined() { return Ok(FormatOptions { frac: Frac::Auto, round_ns: 1, mode: default_mode }); }
    if !value.is_object() { return Err(type_error("options must be an object")); }
    let unit_raw = get_field(vm, host, value, "smallestUnit")?;
    let digits_raw = get_field(vm, host, value, "fractionalSecondDigits")?;
    if !unit_raw.is_undefined() && !digits_raw.is_undefined() { return Err(range_error("smallestUnit and fractionalSecondDigits cannot both be present")); }
    let mode_raw = get_field(vm, host, value, "roundingMode")?;
    let mode = if mode_raw.is_undefined() { default_mode } else { RoundMode::parse(&to_text(vm, mode_raw)?).ok_or_else(|| range_error("invalid roundingMode"))? };
    let inc_raw = get_field(vm, host, value, "roundingIncrement")?;
    let increment = if inc_raw.is_undefined() { 1i64 } else { to_int_exact(vm, inc_raw, "roundingIncrement must be an integer")? };
    let (mut frac, mut scale) = (Frac::Auto, 1i128);
    if !unit_raw.is_undefined() {
        let unit = Unit::parse(&to_text(vm, unit_raw)?).ok_or_else(|| range_error("invalid smallestUnit"))?;
        if unit > Unit::Hour { return Err(range_error("smallestUnit must be hour or smaller")); }
        scale = unit.time_ns().ok_or_else(|| range_error("invalid smallestUnit"))?;
        validate_increment(unit, increment)?;
        frac = Frac::Digits(unit.precision_digits());
    } else if !digits_raw.is_undefined() {
        if let Some(number) = digits_raw.as_f64() {
            if !number.is_finite() || number.fract() != 0.0 || !(0.0..=9.0).contains(&number) { return Err(range_error("fractionalSecondDigits is out of range")); }
            let digits = number as u32; scale = 10i128.pow(9 - digits); frac = Frac::Digits(digits);
        } else if let Some(id) = digits_raw.as_string() {
            if vm.heap.strings.to_rust_string_lossy(id) != "auto" { return Err(range_error("invalid fractionalSecondDigits")); }
        } else { return Err(range_error("invalid fractionalSecondDigits")); }
    } else if increment != 1 { return Err(range_error("roundingIncrement requires smallestUnit")); }
    let round_ns = scale.checked_mul(i128::from(increment)).ok_or_else(|| range_error("roundingIncrement is out of range"))?;
    Ok(FormatOptions { frac, round_ns, mode })
}

pub(crate) fn is_ctor_call(vm: &Vm, this: Value, expected: NativeFnPtr) -> bool {
    let Some(id) = this.as_object() else { return false; };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn { return false; }
    vm.natives.get(header.aux_u32 as usize).is_some_and(|native| core::ptr::fn_addr_eq(native.func, expected))
}
fn create_instant_raw(vm: &mut Vm, proto: Option<ObjectId>, ns: i128) -> R<Value> {
    with_roots(vm, |vm| {
        if let Some(proto) = proto { vm.root_temp(Value::from_object(proto)); }
        let epoch = alloc_epoch_ns(vm, ns);
        vm.root_temp(epoch);
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, proto);
        let value = Value::from_object(id);
        vm.root_temp(value);
        set_hidden(vm, id, HIDDEN_MARK, Value::from_i32(1));
        set_hidden(vm, id, HIDDEN_EPOCH_NS, epoch);
        Ok(value)
    })
}
pub(crate) fn create_instant_value(vm: &mut Vm, ns: i128) -> R<Value> {
    let proto = get_global(vm, "Temporal").and_then(Value::as_object).map(|id| get_hidden(vm, id, HIDDEN_INSTANT_PROTO))
        .and_then(Value::as_object).or(vm.intrinsics.object_proto);
    create_instant_raw(vm, proto, ns)
}
pub(crate) fn instant_epoch_ns(vm: &Vm, this: Value) -> R<i128> {
    let id = this.as_object().filter(|id| is_marked(vm, *id)).ok_or_else(|| type_error("this is not a Temporal.Instant"))?;
    let value = get_hidden(vm, id, HIDDEN_EPOCH_NS);
    let big = value.as_bigint().and_then(|big| vm.heap.bigint(big)).ok_or_else(|| type_error("this is not a Temporal.Instant"))?;
    bigint_to_i128(big).ok_or_else(|| range_error("epoch nanoseconds are out of range"))
}
fn to_instant_ns(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, value: Value) -> R<i128> {
    if let Some(id) = value.as_object() && is_marked(vm, id) { return instant_epoch_ns(vm, value); }
    let text = to_text(vm, value)?;
    let parsed = parse_iso_text(&text)?;
    let offset = parsed.offset_seconds.ok_or_else(|| range_error("Temporal.Instant requires a UTC offset or Z"))?;
    parsed.epoch_ns_with_offset(offset)
}
fn instant_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if !is_ctor_call(vm, this, instant_ctor) { return Err(type_error("Temporal.Instant constructor requires new")); }
    let big = to_bigint(vm, host, arg(args, 0), "epochNanoseconds must be a BigInt")?;
    let ns = bigint_to_i128(&big).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
    check_epoch_ns(ns)?;
    let proto_atom = vm.atoms.intern("prototype");
    let proto = get_property(vm, host, this, proto_atom)?.as_object().or(vm.intrinsics.object_proto);
    create_instant_raw(vm, proto, ns)
}
fn instant_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let ns = to_instant_ns(vm, host, arg(args, 0))?;
    create_instant_value(vm, ns)
}
fn instant_from_epoch_milliseconds(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let number = to_num(vm, arg(args, 0))?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 8.64e15 { return Err(range_error("epochMilliseconds is out of range")); }
    let ns = (number as i128) * 1_000_000;
    check_epoch_ns(ns)?;
    create_instant_value(vm, ns)
}
fn instant_from_epoch_nanoseconds(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let big = to_bigint(vm, host, arg(args, 0), "epochNanoseconds must be a BigInt")?;
    let ns = bigint_to_i128(&big).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
    check_epoch_ns(ns)?;
    create_instant_value(vm, ns)
}
fn instant_compare(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let left = to_instant_ns(vm, host, arg(args, 0))?;
    let right = to_instant_ns(vm, host, arg(args, 1))?;
    Ok(Value::from_i32(match left.cmp(&right) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }))
}
fn instant_epoch_milliseconds(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(Value::from_number(instant_epoch_ns(vm, this)?.div_euclid(NS_PER_MS) as f64))
}
fn instant_epoch_nanoseconds(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(alloc_epoch_ns(vm, instant_epoch_ns(vm, this)?))
}
fn instant_arithmetic(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], subtract: bool) -> R<Value> {
    let ns = instant_epoch_ns(vm, this)?;
    let mut parts = duration_from_value(vm, host, arg(args, 0))?;
    if parts.years != 0 || parts.months != 0 || parts.weeks != 0 || parts.days != 0 {
        return Err(range_error("years, months, weeks, and days are not supported for Temporal.Instant"));
    }
    if subtract { parts = parts.negated(); }
    let result = ns.checked_add(duration_time_ns(parts)?).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
    check_epoch_ns(result)?;
    create_instant_value(vm, result)
}
fn instant_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    instant_arithmetic(vm, host, this, args, false)
}
fn instant_subtract(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    instant_arithmetic(vm, host, this, args, true)
}
fn instant_difference(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], since: bool) -> R<Value> {
    let ns = instant_epoch_ns(vm, this)?;
    let other = to_instant_ns(vm, host, arg(args, 0))?;
    let diff = if since { ns - other } else { other - ns };
    let options = parse_difference_options(vm, host, arg(args, 1), Unit::Second)?;
    if options.largest > Unit::Hour || options.smallest > Unit::Hour {
        return Err(range_error("Temporal.Instant difference supports hour or smaller units"));
    }
    validate_increment(options.smallest, options.increment)?;
    let increment = options.smallest.time_ns().ok_or_else(|| range_error("invalid smallestUnit"))?
        .checked_mul(i128::from(options.increment)).ok_or_else(|| range_error("roundingIncrement is out of range"))?;
    let rounded = round_increment(diff, increment, options.mode);
    duration_to_value(vm, host, balance_time_duration(rounded, options.largest, options.smallest))
}
fn instant_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    instant_difference(vm, host, this, args, false)
}
fn instant_since(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    instant_difference(vm, host, this, args, true)
}
fn instant_round(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let ns = instant_epoch_ns(vm, this)?;
    let options = parse_round_options(vm, host, arg(args, 0), RoundMode::HalfExpand)?;
    if options.unit > Unit::Hour { return Err(range_error("smallestUnit must be hour or smaller")); }
    validate_increment(options.unit, options.increment)?;
    let increment = options.unit.time_ns().ok_or_else(|| range_error("invalid smallestUnit"))?
        .checked_mul(i128::from(options.increment)).ok_or_else(|| range_error("roundingIncrement is out of range"))?;
    let rounded = round_increment(ns, increment, options.mode);
    check_epoch_ns(rounded)?;
    create_instant_value(vm, rounded)
}
fn instant_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    Ok(if instant_epoch_ns(vm, this)? == to_instant_ns(vm, host, arg(args, 0))? { Value::TRUE } else { Value::FALSE })
}
fn instant_to_string_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, options: Option<Value>) -> R<Value> {
    let ns = instant_epoch_ns(vm, this)?;
    let options = options.unwrap_or(Value::UNDEFINED);
    let format = parse_format_options(vm, host, options, RoundMode::Trunc)?;
    let rounded = round_increment(ns, format.round_ns, format.mode);
    check_epoch_ns(rounded)?;
    let zone_raw = if options.is_object() { get_field(vm, host, options, "timeZone")? } else { Value::UNDEFINED };
    let text = if zone_raw.is_undefined() {
        format_local_iso(rounded, 0, format.frac) + "Z"
    } else {
        let zone_text = to_text(vm, zone_raw)?;
        let zone = crate::builtins::temporal::zoned::canonical_time_zone_text(&zone_text)?;
        let offset = crate::builtins::temporal::zoned::zone_offset_seconds(&zone, rounded)?;
        format_local_iso(rounded, i128::from(offset) * NS_PER_SEC, format.frac) + &format_offset_seconds(offset)
    };
    Ok(sval(vm, &text))
}
fn instant_to_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    instant_to_string_impl(vm, host, this, Some(arg(args, 0)))
}
fn instant_to_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    instant_to_string_impl(vm, host, this, None)
}
fn instant_value_of(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> {
    Err(type_error("Temporal.Instant.prototype.valueOf is not supported; use epochNanoseconds"))
}

pub(crate) fn install_instant(vm: &mut Vm, temporal_obj: ObjectId) {
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = alloc_proto(vm, vm.intrinsics.object_proto);
        let proto_value = Value::from_object(proto);
        vm.root_temp(proto_value);
        set_hidden(vm, temporal_obj, HIDDEN_INSTANT_PROTO, proto_value);
        let atom = vm.atoms.intern("Instant");
        let ctor = vm.register_native(atom, instant_ctor);
        vm.root_temp(ctor);
        set_function_meta(vm, ctor, "Instant", 1);
        let ctor_id = ctor.as_object().ok_or_else(|| type_error("Instant constructor missing"))?;
        let (proto_atom, ctor_atom) = (vm.atoms.intern("prototype"), vm.atoms.intern("constructor"));
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, PropertyFlags::NONE)?;
        let _ = define_data(vm, proto, ctor_atom, ctor, METHOD_FLAGS)?;
        let _ = define_data(vm, temporal_obj, atom, ctor, METHOD_FLAGS)?;
        for (name, func, length) in [("from", instant_from as NativeFnPtr, 1), ("fromEpochMilliseconds", instant_from_epoch_milliseconds, 1), ("fromEpochNanoseconds", instant_from_epoch_nanoseconds, 1), ("compare", instant_compare, 2)]
        { add_method(vm, ctor, name, func, length); }
        for (name, func, length) in [("add", instant_add as NativeFnPtr, 1), ("subtract", instant_subtract, 1), ("until", instant_until, 1), ("since", instant_since, 1), ("round", instant_round, 1), ("equals", instant_equals, 1), ("toString", instant_to_string, 0), ("toJSON", instant_to_json, 0), ("valueOf", instant_value_of, 0)]
        { add_method(vm, proto_value, name, func, length); }
        add_accessor(vm, proto_value, "epochMilliseconds", Some(instant_epoch_milliseconds), None);
        add_accessor(vm, proto_value, "epochNanoseconds", Some(instant_epoch_nanoseconds), None);
        let tag = sval(vm, "Temporal.Instant");
        vm.root_temp(tag);
        let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_TO_STRING_TAG), tag, PropertyFlags::CONFIGURABLE)?;
        Ok(())
    });
}
}

pub(crate) use imp::*;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::error::ErrorKind;
    fn eval(source: &str) -> String { crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")) }
    fn expect_error(source: &str) -> ErrorKind { crate::eval_fresh(source).expect_err(source).kind }
    #[test]
    fn instant_construction_and_conversions() {
        assert_eq!(eval("new Temporal.Instant(0n).epochNanoseconds"), "0");
        assert_eq!(eval("new Temporal.Instant(0n).epochMilliseconds"), "0");
        assert_eq!(eval("new Temporal.Instant(-1n).epochMilliseconds"), "-1");
        assert_eq!(eval("Temporal.Instant.from('2020-01-02T03:04:05.006Z').epochNanoseconds"), "1577934245006000000");
        assert_eq!(eval("Temporal.Instant.from('2020-01-02T03:04:05+05:30').toString()"), "2020-01-01T21:34:05Z");
        assert_eq!(eval("Temporal.Instant.fromEpochMilliseconds(1577934245006).toString()"), "2020-01-02T03:04:05.006Z");
        assert_eq!(eval("Temporal.Instant.fromEpochNanoseconds(123456789n).epochNanoseconds"), "123456789");
        assert_eq!(eval("Temporal.Instant.compare(new Temporal.Instant(0n), new Temporal.Instant(1n))"), "-1");
        assert_eq!(eval("new Temporal.Instant(0n).equals(new Temporal.Instant(0n)) + ':' + new Temporal.Instant(0n).equals(new Temporal.Instant(1n))"), "true:false");
        assert_eq!(eval("new Temporal.Instant(0n)[Symbol.toStringTag]"), "Temporal.Instant");
    }

    #[test]
    fn instant_arithmetic_and_rounding() {
        let base = "Temporal.Instant.from('2020-01-01T00:00:00Z')";
        assert_eq!(eval(&format!("{base}.add({{hours: 2, minutes: 30}}).toString()")), "2020-01-01T02:30:00Z");
        assert_eq!(eval(&format!("{base}.subtract('PT1H').toString()")), "2019-12-31T23:00:00Z");
        assert_eq!(eval(&format!("{base}.add('PT1.5S').toString()")), "2020-01-01T00:00:01.500Z");
        let target = "Temporal.Instant.from('2020-01-01T01:30:15Z')";
        assert_eq!(eval(&format!("{base}.until({target}).seconds")), "5415");
        assert_eq!(eval(&format!("{base}.until({target}, {{largestUnit: 'hour'}}).hours")), "1");
        assert_eq!(eval(&format!("{base}.until({target}, {{largestUnit: 'hour'}}).minutes")), "30");
        assert_eq!(eval(&format!("{base}.until({target}, {{largestUnit: 'hour'}}).seconds")), "15");
        assert_eq!(eval(&format!("{base}.since(Temporal.Instant.from('2019-12-31T23:00:00Z'), {{largestUnit: 'hour'}}).hours")), "1");
        assert_eq!(eval("Temporal.Instant.from('2020-01-01T00:30:00Z').round({smallestUnit: 'hour', roundingMode: 'floor'}).toString()"), "2020-01-01T00:00:00Z");
        assert_eq!(eval("Temporal.Instant.from('2020-01-01T00:30:00Z').round({smallestUnit: 'hour'}).toString()"), "2020-01-01T01:00:00Z");
    }

    #[test]
    fn instant_strings_options_and_errors() {
        let instant = "Temporal.Instant.from('2020-01-02T03:04:05.006Z')";
        assert_eq!(eval(&format!("{instant}.toString({{fractionalSecondDigits: 3}})")), "2020-01-02T03:04:05.006Z");
        assert_eq!(eval(&format!("{instant}.toString({{smallestUnit: 'second'}})")), "2020-01-02T03:04:05Z");
        assert_eq!(eval(&format!("{instant}.toString({{timeZone: 'America/New_York'}})")), "2020-01-01T22:04:05.006-05:00");
        assert_eq!(eval(&format!("{instant}.toJSON()")), "2020-01-02T03:04:05.006Z");
        assert_eq!(expect_error("new Temporal.Instant()"), ErrorKind::TypeError);
        assert_eq!(format!("{:?}:{:?}", expect_error("new Temporal.Instant(8640000000000000000001n)"), expect_error("new Temporal.Instant(-8640000000000000000001n)")), "RangeError:RangeError");
        assert_eq!(expect_error("Temporal.Instant.fromEpochMilliseconds(8640000000000000001)"), ErrorKind::RangeError);
        assert_eq!(expect_error("new Temporal.Instant(0n).valueOf()"), ErrorKind::TypeError);
        assert_eq!(expect_error("new Temporal.Instant(0n).add({days: 1})"), ErrorKind::RangeError);
        assert_eq!(expect_error("Temporal.Instant.from('2020-01-01T00:00:00')"), ErrorKind::RangeError);
        assert_eq!(expect_error("Temporal.Instant.from('2020-13-01T00:00:00Z')"), ErrorKind::RangeError);
    }
}
