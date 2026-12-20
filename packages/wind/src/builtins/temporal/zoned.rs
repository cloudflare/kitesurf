// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.ZonedDateTime`, `Temporal.Now`, and the compact time-zone rules
//! for UTC, fixed offsets, and common IANA zones.

use crate::atom::Atom;
use crate::builtins::object::{add_accessor, add_method, define_data, get_global, set_function_meta};
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, construct_value_inner};

use super::super::{R, alloc_proto, arg, fresh_object, set_prop, sval, to_text, with_roots};
use super::instant::*;

#[rustfmt::skip]
mod imp {
use super::*;

const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const HIDDEN_ZONED_PROTO: u32 = 21;
const H: i64 = 3600;
const M: i64 = 60;

const UTC_ALIASES: &[&str] = &["UTC", "Etc/UTC", "Etc/GMT", "GMT", "UCT", "Universal", "Zulu", "Etc/Universal", "Etc/Zulu",
    "GMT+0", "GMT-0", "GMT0", "Etc/GMT+0", "Etc/GMT-0", "Etc/GMT0"];
const ZONE_ALIASES: &[(&str, &str)] = &[
    ("US/Eastern", "America/New_York"), ("US/Central", "America/Chicago"), ("US/Mountain", "America/Denver"),
    ("US/Pacific", "America/Los_Angeles"), ("US/Alaska", "America/Anchorage"), ("US/Hawaii", "Pacific/Honolulu"),
    ("America/Indiana/Indianapolis", "America/New_York"), ("America/Detroit", "America/New_York"),
    ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"), ("GB", "Europe/London"), ("GB-Eire", "Europe/London"),
    ("Europe/Belfast", "Europe/London"), ("Europe/Kiev", "Europe/Kyiv"), ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"), ("Japan", "Asia/Tokyo"), ("PRC", "Asia/Shanghai"), ("ROK", "Asia/Seoul"),
    ("Hongkong", "Asia/Hong_Kong"), ("Singapore", "Asia/Singapore"), ("Australia/ACT", "Australia/Sydney"),
    ("Australia/NSW", "Australia/Sydney"), ("Australia/Canberra", "Australia/Sydney"), ("Australia/Victoria", "Australia/Melbourne"),
    ("Australia/Queensland", "Australia/Brisbane"), ("Australia/West", "Australia/Perth"), ("Australia/South", "Australia/Adelaide"),
    ("NZ", "Pacific/Auckland"),
];

#[derive(Clone, Copy)]
enum Rule { Fixed, Us, Eu, Aus, Nz }

fn zone_rule(zone: &str) -> Option<(i64, Rule)> {
    Some(match zone {
        "UTC" => (0, Rule::Fixed),
        "America/New_York" | "America/Toronto" | "America/Montreal" => (-5 * H, Rule::Us),
        "America/Chicago" | "America/Winnipeg" => (-6 * H, Rule::Us),
        "America/Denver" | "America/Edmonton" => (-7 * H, Rule::Us),
        "America/Los_Angeles" | "America/Vancouver" => (-8 * H, Rule::Us),
        "America/Anchorage" => (-9 * H, Rule::Us),
        "America/Halifax" => (-4 * H, Rule::Us),
        "America/Phoenix" | "America/Hermosillo" => (-7 * H, Rule::Fixed),
        "Pacific/Honolulu" => (-10 * H, Rule::Fixed),
        "America/Sao_Paulo" | "America/Argentina/Buenos_Aires" | "America/Montevideo" => (-3 * H, Rule::Fixed),
        "America/Santiago" => (-4 * H, Rule::Nz),
        "America/Mexico_City" | "America/Monterrey" | "America/Guadalajara" => (-6 * H, Rule::Fixed),
        "America/Bogota" | "America/Lima" | "America/Jamaica" | "America/Panama" => (-5 * H, Rule::Fixed),
        "America/Caracas" | "America/La_Paz" | "America/Manaus" | "America/Cuiaba" => (-4 * H, Rule::Fixed),
        "Europe/London" | "Europe/Dublin" | "Europe/Lisbon" => (0, Rule::Eu),
        "Europe/Berlin" | "Europe/Paris" | "Europe/Madrid" | "Europe/Rome" | "Europe/Amsterdam" | "Europe/Brussels"
        | "Europe/Vienna" | "Europe/Stockholm" | "Europe/Warsaw" | "Europe/Prague" | "Europe/Zurich" | "Europe/Copenhagen"
        | "Europe/Oslo" | "Europe/Budapest" | "Europe/Belgrade" | "Europe/Bratislava" | "Europe/Ljubljana" | "Europe/Zagreb" => (H, Rule::Eu),
        "Europe/Athens" | "Europe/Helsinki" | "Europe/Kyiv" | "Europe/Bucharest" | "Europe/Sofia" | "Europe/Riga"
        | "Europe/Tallinn" | "Europe/Vilnius" => (2 * H, Rule::Eu),
        "Europe/Istanbul" | "Europe/Moscow" | "Europe/Minsk" | "Europe/Volgograd" => (3 * H, Rule::Fixed),
        "Africa/Johannesburg" | "Africa/Maputo" | "Africa/Harare" | "Africa/Cairo" => (2 * H, Rule::Fixed),
        "Africa/Lagos" | "Africa/Tunis" | "Africa/Algiers" | "Africa/Casablanca" => (H, Rule::Fixed),
        "Africa/Nairobi" | "Africa/Addis_Ababa" | "Africa/Kampala" | "Africa/Dar_es_Salaam" => (3 * H, Rule::Fixed),
        "Asia/Tokyo" | "Asia/Seoul" | "Asia/Pyongyang" => (9 * H, Rule::Fixed),
        "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Singapore" | "Asia/Taipei" | "Asia/Manila" | "Asia/Kuala_Lumpur"
        | "Asia/Macau" | "Asia/Chongqing" => (8 * H, Rule::Fixed),
        "Asia/Bangkok" | "Asia/Jakarta" | "Asia/Ho_Chi_Minh" => (7 * H, Rule::Fixed),
        "Asia/Dubai" | "Asia/Riyadh" | "Asia/Kuwait" | "Asia/Qatar" | "Asia/Baghdad" | "Asia/Muscat" => (3 * H, Rule::Fixed),
        "Asia/Karachi" | "Asia/Tashkent" | "Asia/Ashgabat" => (5 * H, Rule::Fixed),
        "Asia/Kolkata" | "Asia/Colombo" => (5 * H + 30 * M, Rule::Fixed),
        "Asia/Dhaka" | "Asia/Almaty" => (6 * H, Rule::Fixed),
        "Asia/Kathmandu" => (5 * H + 45 * M, Rule::Fixed),
        "Asia/Tehran" => (3 * H + 30 * M, Rule::Fixed),
        "Asia/Kabul" => (4 * H + 30 * M, Rule::Fixed),
        "Asia/Yangon" => (6 * H + 30 * M, Rule::Fixed),
        "Australia/Sydney" | "Australia/Melbourne" | "Australia/Canberra" | "Australia/Hobart" => (10 * H, Rule::Aus),
        "Australia/Brisbane" => (10 * H, Rule::Fixed),
        "Australia/Darwin" => (9 * H + 30 * M, Rule::Fixed),
        "Australia/Adelaide" => (9 * H + 30 * M, Rule::Aus),
        "Australia/Perth" => (8 * H, Rule::Fixed),
        "Pacific/Auckland" | "Pacific/Fiji" => (12 * H, Rule::Nz),
        _ => return None,
    })
}

pub(crate) fn canonical_time_zone_text(raw: &str) -> R<String> {
    if UTC_ALIASES.iter().any(|zone| zone.eq_ignore_ascii_case(raw)) { return Ok("UTC".to_owned()); }
    if raw.starts_with('+') || raw.starts_with('-') {
        let secs = parse_offset_seconds(raw).ok_or_else(|| range_error("invalid time zone offset"))?;
        return Ok(format_offset_seconds(secs));
    }
    for (alias, target) in ZONE_ALIASES {
        if alias.eq_ignore_ascii_case(raw) { return Ok((*target).to_owned()); }
    }
    if zone_rule(raw).is_some() { return Ok(raw.to_owned()); }
    Err(range_error("invalid time zone"))
}

fn weekday(days: i64) -> i64 { (days + 4).rem_euclid(7) }
fn first_sunday(year: i64, month: i64) -> i64 {
    let first = days_from_civil(year, month, 1);
    first + (7 - weekday(first)) % 7
}
fn last_sunday(year: i64, month: i64) -> i64 {
    let last = days_from_civil(year, month, days_in_month(year, month));
    last - weekday(last)
}
fn named_offset_seconds(zone: &str, secs: i64) -> i64 {
    let Some((base, rule)) = zone_rule(zone) else { return 0; };
    let (year, _, _) = civil_from_days(secs.div_euclid(86_400));
    match rule {
        Rule::Fixed => base,
        Rule::Us => {
            let start = first_sunday(year, 3) * 86_400 + 7_200 - base;
            let end = first_sunday(year, 11) * 86_400 + 7_200 - (base + H);
            if secs >= start && secs < end { base + H } else { base }
        }
        Rule::Eu => {
            let start = last_sunday(year, 3) * 86_400 + H;
            let end = last_sunday(year, 10) * 86_400 + H;
            if secs >= start && secs < end { base + H } else { base }
        }
        Rule::Aus => {
            let start = first_sunday(year, 10) * 86_400 + 7_200 - base;
            let end = first_sunday(year, 4) * 86_400 + 7_200 - base;
            if secs >= start || secs < end { base + H } else { base }
        }
        Rule::Nz => {
            let start = last_sunday(year, 9) * 86_400 + 7_200 - base;
            let end = first_sunday(year, 4) * 86_400 + 7_200 - base;
            if secs >= start || secs < end { base + H } else { base }
        }
    }
}
pub(crate) fn zone_offset_seconds(zone: &str, epoch_ns: i128) -> R<i64> {
    if zone == "UTC" { return Ok(0); }
    if zone.starts_with('+') || zone.starts_with('-') {
        return parse_offset_seconds(zone).ok_or_else(|| range_error("invalid time zone"));
    }
    if zone_rule(zone).is_none() { return Err(range_error("invalid time zone")); }
    Ok(named_offset_seconds(zone, epoch_ns.div_euclid(NS_PER_SEC) as i64))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Overflow { Constrain, Reject }
#[derive(Clone, Copy, PartialEq, Eq)]
enum Disambiguation { Compatible, Earlier, Later, Reject }
#[derive(Clone, Copy, PartialEq, Eq)]
enum OffsetMode { Reject, Prefer, Ignore, Use }

fn parse_zoned_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<(Overflow, Disambiguation, OffsetMode)> {
    if value.is_undefined() { return Ok((Overflow::Constrain, Disambiguation::Compatible, OffsetMode::Reject)); }
    if !value.is_object() { return Err(type_error("options must be an object")); }
    let overflow = option_text(vm, host, value, "overflow", "constrain")?;
    let overflow = match overflow.as_str() { "constrain" => Overflow::Constrain, "reject" => Overflow::Reject, _ => return Err(range_error("invalid overflow")) };
    let dis = option_text(vm, host, value, "disambiguation", "compatible")?;
    let disambiguation = match dis.as_str() { "compatible" => Disambiguation::Compatible, "earlier" => Disambiguation::Earlier,
        "later" => Disambiguation::Later, "reject" => Disambiguation::Reject, _ => return Err(range_error("invalid disambiguation")) };
    let offset_text = option_text(vm, host, value, "offset", "reject")?;
    let offset_mode = match offset_text.as_str() { "reject" => OffsetMode::Reject, "prefer" => OffsetMode::Prefer,
        "ignore" => OffsetMode::Ignore, "use" => OffsetMode::Use, _ => return Err(range_error("invalid offset option")) };
    Ok((overflow, disambiguation, offset_mode))
}
fn option_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, options: Value, name: &str, default: &str) -> R<String> {
    let raw = get_field(vm, host, options, name)?;
    if raw.is_undefined() { Ok(default.to_owned()) } else { to_text(vm, raw) }
}

fn time_zone_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<String> {
    let _ = host;
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return canonical_time_zone_text(&text);
    }
    if let Some(id) = value.as_object() && get_hidden(vm, id, HIDDEN_MARK) == Value::from_i32(2) {
        let (_, tz, _) = zoned_fields(vm, value)?;
        return Ok(tz);
    }
    Err(type_error("timeZone must be a string"))
}
fn calendar_from_text(text: &str) -> R<String> {
    if text.eq_ignore_ascii_case("iso8601") { Ok("iso8601".to_owned()) } else { Err(range_error("unsupported calendar")) }
}
fn calendar_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<String> {
    if value.is_undefined() { return Ok("iso8601".to_owned()); }
    let text = to_text(vm, value)?;
    let _ = host;
    calendar_from_text(&text)
}
fn field_int(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value, name: &str) -> R<Option<i64>> {
    let raw = get_field(vm, host, object, name)?;
    if raw.is_undefined() { Ok(None) } else { Ok(Some(to_int_trunc(vm, raw, "field must be an integer")?)) }
}
fn field_int_required(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value, name: &str) -> R<i64> {
    field_int(vm, host, object, name)?.ok_or_else(|| type_error("required field is missing"))
}
fn clamp_field(value: i64, min: i64, max: i64, overflow: Overflow) -> R<i64> {
    if (min..=max).contains(&value) { return Ok(value); }
    if overflow == Overflow::Constrain { return Ok(value.clamp(min, max)); }
    Err(range_error("field is out of range"))
}
fn constrain_date(year: i64, month: i64, day: i64, overflow: Overflow) -> R<(i64, i64, i64)> {
    let month = if overflow == Overflow::Constrain { month.clamp(1, 12) }
        else if (1..=12).contains(&month) { month } else { return Err(range_error("month is out of range")); };
    let max_day = days_in_month(year, month);
    let day = if overflow == Overflow::Constrain { day.clamp(1, max_day) }
        else if (1..=max_day).contains(&day) { day } else { return Err(range_error("day is out of range")); };
    Ok((year, month, day))
}

fn resolve_local_epoch(zone: &str, local_ns: i128, disambiguation: Disambiguation) -> R<i128> {
    if zone == "UTC" || zone.starts_with('+') || zone.starts_with('-') {
        let offset = zone_offset_seconds(zone, local_ns)?;
        return check_epoch_ns(local_ns - i128::from(offset) * NS_PER_SEC);
    }
    let mut candidates: Vec<i128> = Vec::new();
    for probe in [local_ns - 2 * NS_PER_DAY, local_ns, local_ns + 2 * NS_PER_DAY] {
        let offset = zone_offset_seconds(zone, probe)?;
        let candidate = local_ns - i128::from(offset) * NS_PER_SEC;
        if zone_offset_seconds(zone, candidate)? == offset && !candidates.contains(&candidate) { candidates.push(candidate); }
    }
    match candidates.len() {
        0 => {
            let before = zone_offset_seconds(zone, local_ns - 2 * NS_PER_DAY)?;
            let after = zone_offset_seconds(zone, local_ns + 2 * NS_PER_DAY)?;
            let earlier = local_ns - i128::from(after) * NS_PER_SEC;
            let later = local_ns - i128::from(before) * NS_PER_SEC;
            let chosen = match disambiguation { Disambiguation::Reject => return Err(range_error("local time does not exist")),
                Disambiguation::Earlier => earlier, _ => later };
            check_epoch_ns(chosen)
        }
        1 => check_epoch_ns(candidates[0]),
        _ => {
            if disambiguation == Disambiguation::Reject { return Err(range_error("local time is ambiguous")); }
            let lower = candidates.iter().min().copied().unwrap_or(candidates[0]);
            let upper = candidates.iter().max().copied().unwrap_or(candidates[0]);
            check_epoch_ns(if disambiguation == Disambiguation::Later { upper } else { lower })
        }
    }
}
fn resolve_local_with_offset(zone: &str, local_ns: i128, offset: Option<i64>, mode: OffsetMode, disambiguation: Disambiguation) -> R<i128> {
    let Some(offset) = offset else { return resolve_local_epoch(zone, local_ns, disambiguation); };
    match mode {
        OffsetMode::Ignore => resolve_local_epoch(zone, local_ns, disambiguation),
        OffsetMode::Use => check_epoch_ns(local_ns - i128::from(offset) * NS_PER_SEC),
        OffsetMode::Reject => {
            let candidate = local_ns - i128::from(offset) * NS_PER_SEC;
            if zone_offset_seconds(zone, candidate)? == offset { check_epoch_ns(candidate) } else { Err(range_error("offset does not match time zone")) }
        }
        OffsetMode::Prefer => {
            let candidate = local_ns - i128::from(offset) * NS_PER_SEC;
            if zone_offset_seconds(zone, candidate).ok() == Some(offset) { check_epoch_ns(candidate) } else { resolve_local_epoch(zone, local_ns, disambiguation) }
        }
    }
}

struct ZonedState { epoch: i128, tz: String, cal: String, offset: i64, local: LocalParts }
fn zoned_fields(vm: &Vm, this: Value) -> R<(i128, String, String)> {
    let id = this.as_object().filter(|id| get_hidden(vm, *id, HIDDEN_MARK) == Value::from_i32(2))
        .ok_or_else(|| type_error("this is not a Temporal.ZonedDateTime"))?;
    let epoch_value = get_hidden(vm, id, HIDDEN_EPOCH_NS);
    let big = epoch_value.as_bigint().and_then(|big| vm.heap.bigint(big))
        .ok_or_else(|| type_error("this is not a Temporal.ZonedDateTime"))?;
    let epoch = bigint_to_i128(big).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
    let tz_id = get_hidden(vm, id, HIDDEN_TIME_ZONE).as_string().ok_or_else(|| type_error("invalid time zone slot"))?;
    let cal_id = get_hidden(vm, id, HIDDEN_CALENDAR).as_string().ok_or_else(|| type_error("invalid calendar slot"))?;
    Ok((epoch, vm.heap.strings.to_rust_string_lossy(tz_id), vm.heap.strings.to_rust_string_lossy(cal_id)))
}
fn zoned_state(vm: &Vm, this: Value) -> R<ZonedState> {
    let (epoch, tz, cal) = zoned_fields(vm, this)?;
    let offset = zone_offset_seconds(&tz, epoch)?;
    let local = local_parts(epoch, i128::from(offset) * NS_PER_SEC);
    Ok(ZonedState { epoch, tz, cal, offset, local })
}
fn create_zoned_raw(vm: &mut Vm, proto: Option<ObjectId>, ns: i128, tz: &str, cal: &str) -> R<Value> {
    with_roots(vm, |vm| {
        if let Some(proto) = proto { vm.root_temp(Value::from_object(proto)); }
        let epoch = alloc_epoch_ns(vm, ns);
        vm.root_temp(epoch);
        let tz_value = sval(vm, tz);
        vm.root_temp(tz_value);
        let cal_value = sval(vm, cal);
        vm.root_temp(cal_value);
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, proto);
        let value = Value::from_object(id);
        vm.root_temp(value);
        set_hidden(vm, id, HIDDEN_MARK, Value::from_i32(2));
        set_hidden(vm, id, HIDDEN_EPOCH_NS, epoch);
        set_hidden(vm, id, HIDDEN_TIME_ZONE, tz_value);
        set_hidden(vm, id, HIDDEN_CALENDAR, cal_value);
        Ok(value)
    })
}
fn create_zoned_value(vm: &mut Vm, ns: i128, tz: &str, cal: &str) -> R<Value> {
    let proto = get_global(vm, "Temporal").and_then(Value::as_object).map(|id| get_hidden(vm, id, HIDDEN_ZONED_PROTO))
        .and_then(Value::as_object).or(vm.intrinsics.object_proto);
    create_zoned_raw(vm, proto, ns, tz, cal)
}
fn zoned_parse_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, item: Value, options: Value) -> R<(i128, String, String)> {
    let (overflow, disambiguation, offset_mode) = parse_zoned_options(vm, host, options)?;
    if let Some(id) = item.as_object() && get_hidden(vm, id, HIDDEN_MARK) == Value::from_i32(2) { return zoned_fields(vm, item); }
    if let Some(id) = item.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let parsed = parse_iso_text(&text)?;
        let (tz, offset) = match (parsed.time_zone.as_deref(), parsed.offset_seconds) {
            (Some(tz), offset) => (canonical_time_zone_text(tz)?, offset),
            (None, Some(offset)) => (format_offset_seconds(offset), None),
            (None, None) => return Err(range_error("timeZone is required")),
        };
        let cal = match parsed.calendar.as_deref() { Some(cal) => calendar_from_text(cal)?, None => "iso8601".to_owned() };
        let epoch = resolve_local_with_offset(&tz, parsed.local_ns(), offset, offset_mode, disambiguation)?;
        return Ok((epoch, tz, cal));
    }
    if !item.is_object() { return Err(type_error("invalid ZonedDateTime input")); }
    let tz_raw = get_field(vm, host, item, "timeZone")?;
    if tz_raw.is_undefined() { return Err(type_error("timeZone is required")); }
    let tz = time_zone_arg(vm, host, tz_raw)?;
    let cal_raw = get_field(vm, host, item, "calendar")?;
    let cal = calendar_arg(vm, host, cal_raw)?;
    let epoch_raw = get_field(vm, host, item, "epochNanoseconds")?;
    if !epoch_raw.is_undefined() {
        let big = to_bigint(vm, host, epoch_raw, "epochNanoseconds must be a BigInt")?;
        let ns = bigint_to_i128(&big).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
        check_epoch_ns(ns)?;
        return Ok((ns, tz, cal));
    }
    let year = field_int_required(vm, host, item, "year")?;
    let month = field_int_required(vm, host, item, "month")?;
    let day = field_int_required(vm, host, item, "day")?;
    let (year, month, day) = constrain_date(year, month, day, overflow)?;
    let hour = clamp_field(field_int(vm, host, item, "hour")?.unwrap_or(0), 0, 23, overflow)?;
    let minute = clamp_field(field_int(vm, host, item, "minute")?.unwrap_or(0), 0, 59, overflow)?;
    let second = clamp_field(field_int(vm, host, item, "second")?.unwrap_or(0), 0, 59, overflow)?;
    let millis = clamp_field(field_int(vm, host, item, "millisecond")?.unwrap_or(0), 0, 999, overflow)?;
    let micros = clamp_field(field_int(vm, host, item, "microsecond")?.unwrap_or(0), 0, 999, overflow)?;
    let nanos = clamp_field(field_int(vm, host, item, "nanosecond")?.unwrap_or(0), 0, 999, overflow)?;
    let offset_raw = get_field(vm, host, item, "offset")?;
    let offset = if offset_raw.is_undefined() { None } else {
        let text = to_text(vm, offset_raw)?;
        Some(parse_offset_seconds(&text).ok_or_else(|| range_error("invalid offset"))?)
    };
    let local = LocalParts { year, month, day, hour, minute, second, nano: millis * 1_000_000 + micros * 1_000 + nanos };
    let epoch = resolve_local_with_offset(&tz, local.local_ns(), offset, offset_mode, disambiguation)?;
    Ok((epoch, tz, cal))
}

fn zoned_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if !is_ctor_call(vm, this, zoned_ctor) { return Err(type_error("Temporal.ZonedDateTime constructor requires new")); }
    let big = to_bigint(vm, host, arg(args, 0), "epochNanoseconds must be a BigInt")?;
    let ns = bigint_to_i128(&big).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
    check_epoch_ns(ns)?;
    let tz = time_zone_arg(vm, host, arg(args, 1))?;
    let cal = calendar_arg(vm, host, arg(args, 2))?;
    let proto_atom = vm.atoms.intern("prototype");
    let proto = crate::vm::get_property(vm, host, this, proto_atom)?.as_object().or(vm.intrinsics.object_proto);
    create_zoned_raw(vm, proto, ns, &tz, &cal)
}
fn zoned_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let (ns, tz, cal) = zoned_parse_value(vm, host, arg(args, 0), arg(args, 1))?;
    create_zoned_value(vm, ns, &tz, &cal)
}
fn zoned_compare(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let left = zoned_parse_value(vm, host, arg(args, 0), Value::UNDEFINED)?;
    let right = zoned_parse_value(vm, host, arg(args, 1), Value::UNDEFINED)?;
    let ordering = left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)).then_with(|| left.2.cmp(&right.2));
    Ok(Value::from_i32(match ordering { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }))
}
fn zoned_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let state = zoned_state(vm, this)?;
    let item = arg(args, 0);
    if !item.is_object() { return Err(type_error("argument must be an object")); }
    let (overflow, disambiguation, offset_mode) = parse_zoned_options(vm, host, arg(args, 1))?;
    let tz_raw = get_field(vm, host, item, "timeZone")?;
    if !tz_raw.is_undefined() && time_zone_arg(vm, host, tz_raw)? != state.tz { return Err(range_error("timeZone cannot be changed")); }
    let cal_raw = get_field(vm, host, item, "calendar")?;
    if !cal_raw.is_undefined() && calendar_arg(vm, host, cal_raw)? != state.cal { return Err(range_error("calendar cannot be changed")); }
    let names = ["year", "month", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];
    let mut fields = [None; 9];
    for (field, name) in fields.iter_mut().zip(names) { *field = field_int(vm, host, item, name)?; }
    let (year, month, day) = constrain_date(fields[0].unwrap_or(state.local.year), fields[1].unwrap_or(state.local.month),
        fields[2].unwrap_or(state.local.day), overflow)?;
    let hour = clamp_field(fields[3].unwrap_or(state.local.hour), 0, 23, overflow)?;
    let minute = clamp_field(fields[4].unwrap_or(state.local.minute), 0, 59, overflow)?;
    let second = clamp_field(fields[5].unwrap_or(state.local.second), 0, 59, overflow)?;
    let cur_ms = state.local.nano / 1_000_000;
    let cur_us = (state.local.nano / 1_000) % 1_000;
    let cur_ns = state.local.nano % 1_000;
    let millis = clamp_field(fields[6].unwrap_or(cur_ms), 0, 999, overflow)?;
    let micros = clamp_field(fields[7].unwrap_or(cur_us), 0, 999, overflow)?;
    let nanos = clamp_field(fields[8].unwrap_or(cur_ns), 0, 999, overflow)?;
    let offset_raw = get_field(vm, host, item, "offset")?;
    let offset = if offset_raw.is_undefined() { None } else {
        let text = to_text(vm, offset_raw)?;
        Some(parse_offset_seconds(&text).ok_or_else(|| range_error("invalid offset"))?)
    };
    let local = LocalParts { year, month, day, hour, minute, second, nano: millis * 1_000_000 + micros * 1_000 + nanos };
    let epoch = resolve_local_with_offset(&state.tz, local.local_ns(), offset, offset_mode, disambiguation)?;
    create_zoned_value(vm, epoch, &state.tz, &state.cal)
}
fn add_months_date(year: i64, month: i64, day: i64, months: i128) -> R<(i64, i64, i64)> {
    let total = i128::from(year) * 12 + i128::from(month - 1) + months;
    let new_year = i64::try_from(total.div_euclid(12)).map_err(|_| range_error("date is out of range"))?;
    let new_month = (total.rem_euclid(12) + 1) as i64;
    Ok((new_year, new_month, day.min(days_in_month(new_year, new_month))))
}
fn zoned_arithmetic(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], subtract: bool) -> R<Value> {
    let state = zoned_state(vm, this)?;
    let mut parts = duration_from_value(vm, host, arg(args, 0))?;
    if subtract { parts = parts.negated(); }
    let added_months = parts.years.checked_mul(12).and_then(|v| v.checked_add(parts.months)).ok_or_else(|| range_error("duration is out of range"))?;
    let (base_year, base_month, base_day) = add_months_date(state.local.year, state.local.month, state.local.day, added_months)?;
    let added_days = parts.weeks.checked_mul(7).and_then(|v| v.checked_add(parts.days)).ok_or_else(|| range_error("duration is out of range"))?;
    let total_days = i128::from(days_from_civil(base_year, base_month, base_day)).checked_add(added_days).ok_or_else(|| range_error("date is out of range"))?;
    let days = i64::try_from(total_days).map_err(|_| range_error("date is out of range"))?;
    let (year, month, day) = civil_from_days(days);
    let local = LocalParts { year, month, day, hour: state.local.hour, minute: state.local.minute, second: state.local.second, nano: state.local.nano };
    let date_epoch = resolve_local_epoch(&state.tz, local.local_ns(), Disambiguation::Compatible)?;
    let result = date_epoch.checked_add(duration_time_ns(parts)?).ok_or_else(|| range_error("epoch nanoseconds are out of range"))?;
    check_epoch_ns(result)?;
    create_zoned_value(vm, result, &state.tz, &state.cal)
}
fn zoned_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    zoned_arithmetic(vm, host, this, args, false)
}
fn zoned_subtract(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    zoned_arithmetic(vm, host, this, args, true)
}
fn calendar_difference(zone: &str, start: i128, end: i128, opts: DiffOptions) -> R<DurationParts> {
    let offset = |epoch: i128| -> R<i64> { zone_offset_seconds(zone, epoch) };
    let start_local = local_parts(start, i128::from(offset(start)?) * NS_PER_SEC);
    let end_local = local_parts(end, i128::from(offset(end)?) * NS_PER_SEC);
    let mut parts = DurationParts::default();
    let mut total_months = (end_local.year - start_local.year) * 12 + (end_local.month - start_local.month);
    if opts.largest >= Unit::Month {
        while total_months > 0 {
            let (cy, cm, cd) = add_months_date(start_local.year, start_local.month, start_local.day, i128::from(total_months))?;
            let candidate = LocalParts { year: cy, month: cm, day: cd, hour: start_local.hour, minute: start_local.minute,
                second: start_local.second, nano: start_local.nano }.local_ns();
            if candidate > end_local.local_ns() { total_months -= 1; } else { break; }
        }
        if total_months < 0 { total_months = 0; }
        if opts.largest >= Unit::Year { parts.years = i128::from(total_months / 12); parts.months = i128::from(total_months % 12); }
        else { parts.months = i128::from(total_months); }
    } else { total_months = 0; }
    let (my, mm, md) = add_months_date(start_local.year, start_local.month, start_local.day, i128::from(total_months))?;
    let mid_local = LocalParts { year: my, month: mm, day: md, hour: start_local.hour, minute: start_local.minute,
        second: start_local.second, nano: start_local.nano };
    let mid_epoch = resolve_local_epoch(zone, mid_local.local_ns(), Disambiguation::Compatible)?;
    let mid_days = days_from_civil(my, mm, md);
    let end_days = end_local.date_days();
    let mut days = end_days - mid_days;
    if days > 0 && end_local.time_ns() < start_local.time_ns() { days -= 1; }
    if days < 0 { days = 0; }
    let (dy, dm, dd) = civil_from_days(mid_days + days);
    let after_local = LocalParts { year: dy, month: dm, day: dd, hour: start_local.hour, minute: start_local.minute,
        second: start_local.second, nano: start_local.nano };
    let after_epoch = resolve_local_epoch(zone, after_local.local_ns(), Disambiguation::Compatible)?;
    let remaining = (end - after_epoch).max(0);
    if opts.largest == Unit::Week { parts.weeks = i128::from(days / 7); parts.days = i128::from(days % 7); }
    else { parts.days = i128::from(days); }
    let _ = mid_epoch;
    let smallest = if opts.smallest <= Unit::Hour { opts.smallest } else { Unit::Hour };
    let unit_ns = smallest.time_ns().ok_or_else(|| range_error("invalid smallestUnit"))?;
    validate_increment(smallest, opts.increment)?;
    let rounded = round_increment(remaining, unit_ns * i128::from(opts.increment), opts.mode);
    let time_parts = balance_time_duration(rounded, Unit::Hour, smallest);
    parts.hours = time_parts.hours; parts.minutes = time_parts.minutes; parts.seconds = time_parts.seconds;
    parts.milliseconds = time_parts.milliseconds; parts.microseconds = time_parts.microseconds; parts.nanoseconds = time_parts.nanoseconds;
    Ok(parts)
}
fn zoned_difference(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], since: bool) -> R<Value> {
    let state = zoned_state(vm, this)?;
    let (other_epoch, _, _) = zoned_parse_value(vm, host, arg(args, 0), Value::UNDEFINED)?;
    let diff = if since { state.epoch - other_epoch } else { other_epoch - state.epoch };
    let opts = parse_difference_options(vm, host, arg(args, 1), Unit::Hour)?;
    validate_increment(opts.smallest, opts.increment)?;
    if opts.largest <= Unit::Hour {
        let unit_ns = opts.smallest.time_ns().ok_or_else(|| range_error("invalid smallestUnit"))?;
        let rounded = round_increment(diff, unit_ns * i128::from(opts.increment), opts.mode);
        return duration_to_value(vm, host, balance_time_duration(rounded, opts.largest, opts.smallest));
    }
    let (start, end) = if diff >= 0 { (state.epoch, other_epoch) } else { (other_epoch, state.epoch) };
    let mut parts = calendar_difference(&state.tz, start, end, opts)?;
    if diff < 0 { parts = parts.negated(); }
    duration_to_value(vm, host, parts)
}
fn zoned_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    zoned_difference(vm, host, this, args, false)
}
fn zoned_since(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    zoned_difference(vm, host, this, args, true)
}
fn zoned_round(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let state = zoned_state(vm, this)?;
    let opts = parse_round_options(vm, host, arg(args, 0), RoundMode::HalfExpand)?;
    if opts.unit > Unit::Day { return Err(range_error("smallestUnit must be day or smaller")); }
    validate_increment(opts.unit, opts.increment)?;
    let result = if opts.unit == Unit::Day {
        let start_local = LocalParts { hour: 0, minute: 0, second: 0, nano: 0, ..state.local }.local_ns();
        let start_epoch = resolve_local_epoch(&state.tz, start_local, Disambiguation::Compatible)?;
        let next = civil_from_days(state.local.date_days() + 1);
        let next_local = LocalParts { year: next.0, month: next.1, day: next.2, hour: 0, minute: 0, second: 0, nano: 0 }.local_ns();
        let end_epoch = resolve_local_epoch(&state.tz, next_local, Disambiguation::Compatible)?;
        let day_ns = end_epoch - start_epoch;
        let delta = round_increment(state.epoch - start_epoch, day_ns, opts.mode);
        if delta >= day_ns { end_epoch } else { start_epoch + delta }
    } else {
        let unit_ns = opts.unit.time_ns().ok_or_else(|| range_error("invalid smallestUnit"))?;
        let local_ns = state.epoch + i128::from(state.offset) * NS_PER_SEC;
        let rounded_local = round_increment(local_ns, unit_ns * i128::from(opts.increment), opts.mode);
        resolve_local_epoch(&state.tz, rounded_local, Disambiguation::Compatible)?
    };
    check_epoch_ns(result)?;
    create_zoned_value(vm, result, &state.tz, &state.cal)
}
fn zoned_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let (epoch, tz, cal) = zoned_fields(vm, this)?;
    let other = zoned_parse_value(vm, host, arg(args, 0), Value::UNDEFINED)?;
    Ok(if (epoch, tz, cal) == other { Value::TRUE } else { Value::FALSE })
}
fn zoned_to_instant(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let (epoch, _, _) = zoned_fields(vm, this)?;
    create_instant_value(vm, epoch)
}
fn zoned_epoch_milliseconds(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(Value::from_number(zoned_state(vm, this)?.epoch.div_euclid(NS_PER_MS) as f64))
}
fn zoned_epoch_nanoseconds(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(alloc_epoch_ns(vm, zoned_state(vm, this)?.epoch))
}
fn zoned_time_zone_id(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(sval(vm, &zoned_state(vm, this)?.tz))
}
fn zoned_calendar_id(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(sval(vm, &zoned_state(vm, this)?.cal))
}
fn zoned_offset(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(sval(vm, &format_offset_seconds(zoned_state(vm, this)?.offset)))
}
fn zoned_offset_nanoseconds(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    Ok(Value::from_number(zoned_state(vm, this)?.offset as f64 * 1_000_000_000.0))
}
macro_rules! local_getter {
    ($name:ident, $value:expr) => {
        fn $name(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
            let state = zoned_state(vm, this)?;
            Ok(Value::from_number($value((&state).local)))
        }
    };
}
local_getter!(zoned_year, |p: LocalParts| p.year as f64);
local_getter!(zoned_month, |p: LocalParts| p.month as f64);
local_getter!(zoned_day, |p: LocalParts| p.day as f64);
local_getter!(zoned_hour, |p: LocalParts| p.hour as f64);
local_getter!(zoned_minute, |p: LocalParts| p.minute as f64);
local_getter!(zoned_second, |p: LocalParts| p.second as f64);
local_getter!(zoned_millisecond, |p: LocalParts| (p.nano / 1_000_000) as f64);
local_getter!(zoned_microsecond, |p: LocalParts| ((p.nano / 1_000) % 1_000) as f64);
local_getter!(zoned_nanosecond, |p: LocalParts| (p.nano % 1_000) as f64);
fn zoned_hours_in_day(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    let state = zoned_state(vm, this)?;
    let start_local = LocalParts { hour: 0, minute: 0, second: 0, nano: 0, ..state.local }.local_ns();
    let start = resolve_local_epoch(&state.tz, start_local, Disambiguation::Compatible)?;
    let next = civil_from_days(state.local.date_days() + 1);
    let next_local = LocalParts { year: next.0, month: next.1, day: next.2, hour: 0, minute: 0, second: 0, nano: 0 }.local_ns();
    let end = resolve_local_epoch(&state.tz, next_local, Disambiguation::Compatible)?;
    Ok(Value::from_number((end - start) as f64 / NS_PER_HOUR as f64))
}
fn zoned_to_string_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, options: Option<Value>) -> R<Value> {
    let state = zoned_state(vm, this)?;
    let options = options.unwrap_or(Value::UNDEFINED);
    let format = parse_format_options(vm, host, options, RoundMode::Trunc)?;
    let mut tz_name = "auto".to_owned();
    let mut offset_option = "auto".to_owned();
    let mut cal_name = "auto".to_owned();
    if options.is_object() {
        tz_name = option_choice(vm, host, options, "timeZoneName", &["auto", "never", "critical"])?;
        offset_option = option_choice(vm, host, options, "offset", &["auto", "never"])?;
        cal_name = option_choice(vm, host, options, "calendarName", &["auto", "always", "never", "critical"])?;
    }
    let (epoch, offset_used) = if format.round_ns <= 1 {
        (state.epoch, state.offset)
    } else {
        let local_ns = state.epoch + i128::from(state.offset) * NS_PER_SEC;
        let rounded = round_increment(local_ns, format.round_ns, format.mode);
        let epoch = resolve_local_epoch(&state.tz, rounded, Disambiguation::Compatible)?;
        check_epoch_ns(epoch)?;
        (epoch, zone_offset_seconds(&state.tz, epoch)?)
    };
    let mut text = format_local_iso(epoch, i128::from(offset_used) * NS_PER_SEC, format.frac);
    if offset_option != "never" { text.push_str(&format_offset_seconds(offset_used)); }
    let named = !state.tz.starts_with('+') && !state.tz.starts_with('-');
    if tz_name != "never" && (named || tz_name == "critical") {
        let critical = if tz_name == "critical" { "!" } else { "" };
        text.push_str(&format!("[{critical}{}]", state.tz));
    }
    let include_cal = match cal_name.as_str() { "never" => false, "always" | "critical" => true, _ => state.cal != "iso8601" };
    if include_cal {
        let critical = if cal_name == "critical" { "!" } else { "" };
        text.push_str(&format!("[{critical}u-ca={}]", state.cal));
    }
    Ok(sval(vm, &text))
}
fn option_choice(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, options: Value, name: &str, allowed: &[&str]) -> R<String> {
    let raw = get_field(vm, host, options, name)?;
    if raw.is_undefined() { return Ok("auto".to_owned()); }
    let text = to_text(vm, raw)?;
    if allowed.contains(&text.as_str()) { Ok(text) } else { Err(range_error("invalid option value")) }
}
fn zoned_to_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    zoned_to_string_impl(vm, host, this, Some(arg(args, 0)))
}
fn zoned_to_json(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    zoned_to_string_impl(vm, host, this, None)
}
fn zoned_value_of(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> {
    Err(type_error("Temporal.ZonedDateTime.prototype.valueOf is not supported; use epochNanoseconds"))
}

fn system_time_zone(host: &dyn HostHooks<Vm>) -> String {
    let offset_secs = i64::from(host.local_tz_offset_ms(host.now_ms())).div_euclid(1_000);
    if offset_secs == 0 { "UTC".to_owned() } else { format_offset_seconds(offset_secs) }
}
fn now_ns(host: &dyn HostHooks<Vm>) -> R<i128> {
    let ms = host.now_ms();
    if !ms.is_finite() { return Err(range_error("clock is invalid")); }
    let whole = ms.trunc();
    let fraction = ((ms - whole) * 1_000_000.0).trunc() as i128;
    check_epoch_ns(whole as i128 * 1_000_000 + fraction)
}
fn now_zone(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<String> {
    if value.is_undefined() { Ok(system_time_zone(host)) } else { time_zone_arg(vm, host, value) }
}
fn now_local(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<LocalParts> {
    let zone = now_zone(vm, host, arg(args, 0))?;
    let ns = now_ns(host)?;
    let offset = zone_offset_seconds(&zone, ns)?;
    Ok(local_parts(ns, i128::from(offset) * NS_PER_SEC))
}
fn make_plain(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, names: &[&str], values: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in values { vm.root_temp(value); }
        if let Some(ctor) = temporal_constructor(vm, host, name)? {
            vm.root_temp(ctor);
            return construct_value_inner(vm, host, ctor, values);
        }
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let object = Value::from_object(id);
        vm.root_temp(object);
        for (field, &value) in names.iter().zip(values) { set_prop(vm, host, object, field, value); }
        Ok(object)
    })
}
fn num(value: i64) -> Value { Value::from_number(value as f64) }
fn now_time_zone_id(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> {
    Ok(sval(vm, &system_time_zone(host)))
}
fn now_instant(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> {
    create_instant_value(vm, now_ns(host)?)
}
fn now_zoned_date_time_iso(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let zone = now_zone(vm, host, arg(args, 0))?;
    create_zoned_value(vm, now_ns(host)?, &zone, "iso8601")
}
fn now_plain_date_iso(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let local = now_local(vm, host, args)?;
    let values = [num(local.year), num(local.month), num(local.day)];
    make_plain(vm, host, "PlainDate", &["year", "month", "day"], &values)
}
fn now_plain_time_iso(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let local = now_local(vm, host, args)?;
    let values = [num(local.hour), num(local.minute), num(local.second), num(local.nano / 1_000_000),
        num((local.nano / 1_000) % 1_000), num(local.nano % 1_000)];
    make_plain(vm, host, "PlainTime", &["hour", "minute", "second", "millisecond", "microsecond", "nanosecond"], &values)
}
fn now_plain_date_time_iso(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let local = now_local(vm, host, args)?;
    let values = [num(local.year), num(local.month), num(local.day), num(local.hour), num(local.minute), num(local.second),
        num(local.nano / 1_000_000), num((local.nano / 1_000) % 1_000), num(local.nano % 1_000)];
    make_plain(vm, host, "PlainDateTime", &["year", "month", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond"], &values)
}

pub(crate) fn install_zoned_and_now(vm: &mut Vm, temporal_obj: ObjectId) {
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = alloc_proto(vm, vm.intrinsics.object_proto);
        let proto_value = Value::from_object(proto);
        vm.root_temp(proto_value);
        set_hidden(vm, temporal_obj, HIDDEN_ZONED_PROTO, proto_value);
        let atom = vm.atoms.intern("ZonedDateTime");
        let ctor = vm.register_native(atom, zoned_ctor);
        vm.root_temp(ctor);
        set_function_meta(vm, ctor, "ZonedDateTime", 3);
        let ctor_id = ctor.as_object().ok_or_else(|| type_error("ZonedDateTime constructor missing"))?;
        let (proto_atom, ctor_atom) = (vm.atoms.intern("prototype"), vm.atoms.intern("constructor"));
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, PropertyFlags::NONE)?;
        let _ = define_data(vm, proto, ctor_atom, ctor, METHOD_FLAGS)?;
        let _ = define_data(vm, temporal_obj, atom, ctor, METHOD_FLAGS)?;
        for (name, func, length) in [("from", zoned_from as NativeFnPtr, 1), ("compare", zoned_compare, 2)] {
            add_method(vm, ctor, name, func, length);
        }
        for (name, func, length) in [("with", zoned_with as NativeFnPtr, 1), ("add", zoned_add, 1), ("subtract", zoned_subtract, 1),
            ("until", zoned_until, 1), ("since", zoned_since, 1), ("round", zoned_round, 1), ("equals", zoned_equals, 1),
            ("toInstant", zoned_to_instant, 0), ("toString", zoned_to_string, 0), ("toJSON", zoned_to_json, 0),
            ("valueOf", zoned_value_of, 0)]
        { add_method(vm, proto_value, name, func, length); }
        for (name, getter) in [("epochMilliseconds", zoned_epoch_milliseconds as NativeFnPtr), ("epochNanoseconds", zoned_epoch_nanoseconds),
            ("timeZoneId", zoned_time_zone_id), ("calendarId", zoned_calendar_id), ("offset", zoned_offset),
            ("offsetNanoseconds", zoned_offset_nanoseconds), ("year", zoned_year), ("month", zoned_month), ("day", zoned_day),
            ("hour", zoned_hour), ("minute", zoned_minute), ("second", zoned_second), ("millisecond", zoned_millisecond),
            ("microsecond", zoned_microsecond), ("nanosecond", zoned_nanosecond), ("hoursInDay", zoned_hours_in_day)]
        { add_accessor(vm, proto_value, name, Some(getter), None); }
        let tag = sval(vm, "Temporal.ZonedDateTime");
        vm.root_temp(tag);
        let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_TO_STRING_TAG), tag, PropertyFlags::CONFIGURABLE)?;
        let now = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let now_value = Value::from_object(now);
        vm.root_temp(now_value);
        for (name, func) in [("timeZoneId", now_time_zone_id as NativeFnPtr), ("instant", now_instant),
            ("plainDateTimeISO", now_plain_date_time_iso), ("plainDateISO", now_plain_date_iso),
            ("plainTimeISO", now_plain_time_iso), ("zonedDateTimeISO", now_zoned_date_time_iso)]
        { add_method(vm, now_value, name, func, 0); }
        let now_atom = vm.atoms.intern("Now");
        let _ = define_data(vm, temporal_obj, now_atom, now_value, METHOD_FLAGS)?;
        Ok(())
    });
}
}

pub(crate) use imp::*;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::error::ErrorKind;
    use crate::host::HostHooks;
    use crate::vm::Vm;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn expect_error(source: &str) -> ErrorKind {
        crate::eval_fresh(source).expect_err(source).kind
    }

    #[test]
    fn zoned_construction_and_fixed_offsets() {
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, 'UTC').toString()"), "1970-01-01T00:00:00+00:00[UTC]");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, '+05:30').timeZoneId"), "+05:30");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, '+05:30').offset"), "+05:30");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, '+05:30').toString()"), "1970-01-01T05:30:00+05:30");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, '+05:30:15').offset"), "+05:30:15");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, '+05:30:15').offsetNanoseconds"), "19815000000000");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, 'Etc/UTC').timeZoneId"), "UTC");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, 'GMT').timeZoneId"), "UTC");
        assert_eq!(eval("Temporal.ZonedDateTime.from({year: 2020, month: 1, day: 2, hour: 3, minute: 4, timeZone: 'UTC'}).toString()"), "2020-01-02T03:04:00+00:00[UTC]");
        assert_eq!(eval("Temporal.ZonedDateTime.from('2020-01-02T03:04:00-05:00[America/New_York]').toString()"), "2020-01-02T03:04:00-05:00[America/New_York]");
        assert_eq!(eval("Temporal.ZonedDateTime.compare(new Temporal.ZonedDateTime(0n, 'UTC'), new Temporal.ZonedDateTime(1n, 'UTC'))"), "-1");
        assert_eq!(eval("Temporal.ZonedDateTime.from('2020-07-01T08:00:00-04:00[America/New_York]').hour"), "8");
        assert_eq!(eval("Temporal.ZonedDateTime.from('2020-07-01T08:00:00-04:00[America/New_York]').offset"), "-04:00");
        assert_eq!(expect_error("Temporal.ZonedDateTime.from('2020-07-01T12:00:00Z[America/New_York]')"), ErrorKind::RangeError);
    }

    #[test]
    fn zoned_getters_arithmetic_and_with() {
        let zdt = "Temporal.ZonedDateTime.from('2020-01-02T03:04:05.006007008+05:30')";
        assert_eq!(eval(&format!("{zdt}.year + ':' + {zdt}.month + ':' + {zdt}.day")), "2020:1:2");
        assert_eq!(eval(&format!("{zdt}.hour + ':' + {zdt}.minute + ':' + {zdt}.second")), "3:4:5");
        assert_eq!(eval(&format!("{zdt}.millisecond + ':' + {zdt}.microsecond + ':' + {zdt}.nanosecond")), "6:7:8");
        assert_eq!(eval(&format!("{zdt}.epochMilliseconds")), "1577914445006");
        assert_eq!(eval(&format!("{zdt}.hoursInDay")), "24");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, 'UTC').add({days: 1, hours: 2}).toString()"), "1970-01-02T02:00:00+00:00[UTC]");
        assert_eq!(eval("new Temporal.ZonedDateTime(0n, 'UTC').subtract('PT30M').toString()"), "1969-12-31T23:30:00+00:00[UTC]");
        assert_eq!(eval(&format!("{zdt}.with({{hour: 10, minute: 20}}).hour + ':' + {zdt}.with({{hour: 10, minute: 20}}).minute")), "10:20");
        assert_eq!(eval(&format!("{zdt}.equals({zdt})")), "true");
        assert_eq!(eval(&format!("{zdt}.toInstant().toString()")), "2020-01-01T21:34:05.006007008Z");
        assert_eq!(eval("Temporal.ZonedDateTime.from('2020-01-01T00:00:00Z').until(Temporal.ZonedDateTime.from('2020-01-02T06:00:00Z'), {largestUnit: 'day'}).days"), "1");
        assert_eq!(eval("Temporal.ZonedDateTime.from('2020-01-01T00:00:00Z[UTC]').round({smallestUnit: 'hour'}).toString()"), "2020-01-01T00:00:00+00:00[UTC]");
    }

    #[test]
    fn now_methods_and_errors() {
        assert_eq!(eval("Temporal.Now.timeZoneId()"), "UTC");
        assert_eq!(eval("Temporal.Now.instant().epochNanoseconds"), "0");
        assert_eq!(eval("Temporal.Now.zonedDateTimeISO().timeZoneId"), "UTC");
        assert_eq!(eval("Temporal.Now.plainDateISO().year"), "1970");
        assert_eq!(eval("Temporal.Now.plainTimeISO().hour"), "0");
        assert_eq!(eval("Temporal.Now.plainDateTimeISO().month"), "1");
        assert_eq!(expect_error("new Temporal.ZonedDateTime(0n)"), ErrorKind::TypeError);
        assert_eq!(expect_error("new Temporal.ZonedDateTime(8640000000000000000001n, 'UTC')"), ErrorKind::RangeError);
        assert_eq!(expect_error("new Temporal.ZonedDateTime(0n, 'Mars/Olympus')"), ErrorKind::RangeError);
        assert_eq!(expect_error("new Temporal.ZonedDateTime(0n, 'UTC').valueOf()"), ErrorKind::TypeError);
        assert_eq!(expect_error("Temporal.ZonedDateTime.from({year: 2020, month: 1, day: 1})"), ErrorKind::TypeError);
        assert_eq!(eval("Temporal.ZonedDateTime.from({year: 2020, month: 1, day: 32, timeZone: 'UTC'}).day"), "31");
    }

    struct ClockHost { now: f64, offset_ms: i32 }
    impl HostHooks<Vm> for ClockHost {
        fn now_ms(&self) -> f64 { self.now }
        fn local_tz_offset_ms(&self, _utc_ms: f64) -> i32 { self.offset_ms }
    }

    #[test]
    fn now_uses_host_clock_and_offset() {
        let mut realm = crate::Realm::new().expect("realm");
        let mut host = ClockHost { now: 1_577_934_245_006.0, offset_ms: 3_600_000 };
        let value = realm.eval_value("Temporal.Now.timeZoneId()", &mut host).expect("zone");
        let id = value.as_string().expect("string");
        assert_eq!(realm.vm.heap.strings.to_rust_string_lossy(id), "+01:00");
        let value = realm.eval_value("Temporal.Now.zonedDateTimeISO().toString()", &mut host).expect("zoned");
        let id = value.as_string().expect("string");
        assert_eq!(realm.vm.heap.strings.to_rust_string_lossy(id), "2020-01-02T04:04:05.006+01:00");
    }
}
