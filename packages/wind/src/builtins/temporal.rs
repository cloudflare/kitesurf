// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure-Rust Temporal plain calendar/time types and `Temporal.Duration`.

pub mod calendar;
pub mod duration;
pub mod instant;
pub mod plain;
pub mod zoned;

use crate::atom::Atom;
use crate::builtins::object::{add_accessor, define_data, set_function_meta};
use crate::builtins::{FLAG_NON_CONSTRUCTIBLE, R, err, fresh_object, to_num, to_text};
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

pub(crate) const METHOD_FLAGS: PropertyFlags =
    PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const DAY_BIAS: i64 = 100_000_001;
const TAG_SHIFT: u32 = 75;
const DAY_MASK: u128 = (1 << 28) - 1;
const NANO_MASK: u128 = (1 << 47) - 1;

/// Internal slot tag for `Temporal.PlainDate`.
pub(crate) const TAG_DATE: u32 = 1;
/// Internal slot tag for `Temporal.PlainTime`.
pub(crate) const TAG_TIME: u32 = 2;
/// Internal slot tag for `Temporal.PlainDateTime`.
pub(crate) const TAG_DATETIME: u32 = 3;
/// Internal slot tag for `Temporal.PlainYearMonth`.
pub(crate) const TAG_YEAR_MONTH: u32 = 4;
/// Internal slot tag for `Temporal.PlainMonthDay`.
pub(crate) const TAG_MONTH_DAY: u32 = 5;
/// Internal slot tag for `Temporal.Duration`.
pub(crate) const TAG_DURATION: u32 = 6;

fn pack_slots(tag: u32, primary: i64, secondary: i64) -> u128 {
    let biased = ((primary + DAY_BIAS) as u128) & DAY_MASK;
    let second = (secondary as u128) & NANO_MASK;
    biased | (second << 28) | ((u128::from(tag)) << TAG_SHIFT)
}

fn write_slots(vm: &mut Vm, id: ObjectId, tag: u32, primary: i64, secondary: i64) {
    let packed = pack_slots(tag, primary, secondary);
    let mut header = vm.heap.header(id);
    header.payload = packed as u64;
    header.aux_u32 = (packed >> 64) as u32;
    vm.heap.set_header(id, &header);
}

fn raw_slots(vm: &Vm, id: ObjectId) -> (u32, i64, i64) {
    let header = vm.heap.header(id);
    let packed = u128::from(header.payload) | (u128::from(header.aux_u32) << 64);
    let tag = ((packed >> TAG_SHIFT) & 0x1f) as u32;
    let primary = ((packed & DAY_MASK) as i64) - DAY_BIAS;
    let secondary = ((packed >> 28) & NANO_MASK) as i64;
    (tag, primary, secondary)
}

/// Allocates a Temporal instance whose internal slots are packed in the header.
pub(crate) fn make_instance(
    vm: &mut Vm,
    proto: ObjectId,
    tag: u32,
    primary: i64,
    secondary: i64,
) -> Value {
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        Some(proto),
    );
    write_slots(vm, id, tag, primary, secondary);
    Value::from_object(id)
}

/// Reads the packed internal slots when the object carries `tag`.
pub(crate) fn instance_slots(vm: &Vm, value: Value, tag: u32) -> Option<(i64, i64)> {
    let id = value.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Ordinary {
        return None;
    }
    let (raw_tag, primary, secondary) = raw_slots(vm, id);
    (raw_tag == tag).then_some((primary, secondary))
}

fn has_any_slots(vm: &Vm, id: ObjectId) -> bool {
    vm.heap.kind_of(id) == ObjectKind::Ordinary && (1..=TAG_DURATION).contains(&raw_slots(vm, id).0)
}

/// Marks a native function value as non-constructible.
pub(crate) fn mark_non_ctor(vm: &mut Vm, value: Value) {
    let Some(id) = value.as_object() else {
        return;
    };
    let mut header = vm.heap.header(id);
    header.flags = (header.flags & !FLAG_CTOR) | FLAG_NON_CONSTRUCTIBLE;
    vm.heap.set_header(id, &header);
}

/// Registers and defines a method with the given function length.
pub(crate) fn add_method_len(
    vm: &mut Vm,
    target: ObjectId,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    set_function_meta(vm, native, name, length);
    mark_non_ctor(vm, native);
    let _ = define_data(vm, target, atom, native, METHOD_FLAGS);
}

/// Registers and defines a prototype getter accessor.
pub(crate) fn add_getter(vm: &mut Vm, target: ObjectId, name: &str, func: NativeFnPtr) {
    add_accessor(vm, Value::from_object(target), name, Some(func), None);
}

fn proto_atom(vm: &mut Vm, name: &str) -> Atom {
    vm.atoms.intern(&format!("__ks_temporal_proto_{name}"))
}

fn store_proto(vm: &mut Vm, name: &str, id: ObjectId) {
    let atom = proto_atom(vm, name);
    vm.declare_global(atom, Value::from_object(id), true);
}

/// Looks up an installed prototype by constructor name.
pub(crate) fn intrinsic_proto(vm: &mut Vm, name: &str) -> R<ObjectId> {
    let atom = proto_atom(vm, name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(Value::as_object)
        .ok_or_else(|| err(ErrorKind::TypeError, "missing Temporal prototype"))
}

/// Creates a prototype, constructor, and `Temporal` property for one type.
pub(crate) fn add_constructor(
    vm: &mut Vm,
    temporal: ObjectId,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) -> R<(ObjectId, ObjectId)> {
    let base = vm.enter_roots();
    let object_proto = vm.intrinsics.object_proto;
    let proto = crate::builtins::alloc_proto(vm, object_proto);
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    vm.root_temp(native);
    let result = (|| -> R<(ObjectId, ObjectId)> {
        let ctor_id = native
            .as_object()
            .ok_or_else(|| err(ErrorKind::InternalError, "constructor allocation failed"))?;
        {
            let mut header = vm.heap.header(ctor_id);
            header.flags = (header.flags & !FLAG_NON_CONSTRUCTIBLE) | FLAG_CTOR;
            vm.heap.set_header(ctor_id, &header);
        }
        let proto_atom = vm.atoms.intern("prototype");
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, PropertyFlags::NONE);
        set_function_meta(vm, native, name, length);
        let _ = define_data(vm, temporal, atom, native, METHOD_FLAGS);
        let ctor_atom = vm.atoms.intern("constructor");
        let _ = define_data(vm, proto, ctor_atom, native, METHOD_FLAGS);
        store_proto(vm, name, proto);
        Ok((proto, ctor_id))
    })();
    vm.exit_roots(base);
    result
}

fn proto_chain_has(vm: &Vm, start: ObjectId, target: ObjectId) -> bool {
    let mut current = Some(start);
    for _ in 0..64 {
        let Some(id) = current else {
            return false;
        };
        if id == target {
            return true;
        }
        current = vm.heap.proto_of(id);
    }
    false
}

/// Creates or fills the instance for a Temporal constructor call.
pub(crate) fn allocate_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    func: NativeFnPtr,
    name: &str,
    slots: (u32, i64, i64),
) -> R<Value> {
    let (tag, primary, secondary) = slots;
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, &format!("{name} requires 'new'")));
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::NativeFn {
        let matches = vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| core::ptr::fn_addr_eq(native.func, func));
        if !matches {
            return Err(err(ErrorKind::TypeError, &format!("{name} requires 'new'")));
        }
        let proto_atom = vm.atoms.intern("prototype");
        let proto = get_property(vm, host, this, proto_atom)?;
        let proto_id = proto
            .as_object()
            .or(vm.intrinsics.object_proto)
            .ok_or_else(|| err(ErrorKind::TypeError, "prototype missing"))?;
        return Ok(make_instance(vm, proto_id, tag, primary, secondary));
    }
    if header.kind == ObjectKind::Ordinary && !has_any_slots(vm, id) {
        let target = intrinsic_proto(vm, name)?;
        if proto_chain_has(vm, id, target) {
            write_slots(vm, id, tag, primary, secondary);
            return Ok(Value::from_object(id));
        }
    }
    Err(err(ErrorKind::TypeError, &format!("{name} requires 'new'")))
}

/// Converts a value with spec `ToIntegerWithTruncation`.
pub(crate) fn to_integer_trunc(vm: &mut Vm, value: Value) -> R<i64> {
    if let Some(int) = value.as_i32() {
        return Ok(i64::from(int));
    }
    let number = to_num(vm, value)?;
    if !number.is_finite() {
        return Err(err(ErrorKind::RangeError, "value must be a finite integer"));
    }
    let truncated = number.trunc();
    if truncated.abs() > 9_007_199_254_740_991.0 {
        return Err(err(ErrorKind::RangeError, "value out of range"));
    }
    Ok(truncated as i64)
}

/// Reads an option property, treating `undefined` options as an empty object.
pub(crate) fn option_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> R<Value> {
    if options.is_undefined() {
        return Ok(Value::UNDEFINED);
    }
    if !options.is_object() {
        return Err(err(ErrorKind::TypeError, "options must be an object"));
    }
    let atom = vm.atoms.intern(name);
    get_property(vm, host, options, atom)
}

/// Reads a string-valued option, returning `None` when absent.
pub(crate) fn option_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> R<Option<String>> {
    let value = option_value(vm, host, options, name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(to_text(vm, value)?))
}

/// Reads an overflow option, defaulting to `constrain`.
pub(crate) fn option_constrain(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> R<bool> {
    match option_string(vm, host, options, "overflow")?.as_deref() {
        None | Some("constrain") => Ok(true),
        Some("reject") => Ok(false),
        Some(_) => Err(err(
            ErrorKind::RangeError,
            "overflow must be constrain or reject",
        )),
    }
}

/// Installs the full `Temporal` namespace (plain types, Duration, Instant, ZonedDateTime, Now).
pub fn install_temporal_builtins(vm: &mut Vm) {
    let base = vm.enter_roots();
    let object_proto = vm.intrinsics.object_proto;
    let temporal = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        object_proto,
    );
    let value = Value::from_object(temporal);
    vm.root_temp(value);
    let tag_key = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_val = crate::builtins::sval(vm, "Temporal");
    let _ = define_data(vm, temporal, tag_key, tag_val, PropertyFlags::CONFIGURABLE);
    let atom = vm.atoms.intern("Temporal");
    vm.declare_global(atom, value, true);
    plain::install_plain_temporal(vm, temporal);
    duration::install_duration(vm, temporal);
    instant::install_instant(vm, temporal);
    zoned::install_zoned_and_now(vm, temporal);
    vm.exit_roots(base);
}

#[cfg(test)]
pub fn install_temporal_plain_only(vm: &mut Vm) {
    install_temporal_builtins(vm);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::realm::Realm;

    fn eval(src: &str) -> String {
        let mut realm = Realm::new().expect("realm");
        install_temporal_plain_only(&mut realm.vm);
        let mut host = crate::DefaultHost;
        let value = realm
            .vm
            .eval_source(src, &mut host)
            .unwrap_or_else(|error| panic!("{src}: {error}"));
        let text = crate::vm::ops::to_string_value(&mut realm.vm, value).expect("string");
        let id = text.as_string().expect("string value");
        realm.vm.heap.strings.to_rust_string_lossy(id)
    }

    fn eval_err(src: &str) -> ErrorKind {
        let mut realm = Realm::new().expect("realm");
        install_temporal_plain_only(&mut realm.vm);
        let mut host = crate::DefaultHost;
        realm.vm.eval_source(src, &mut host).expect_err(src).kind
    }

    #[test]
    fn calendar_math_and_parsing() {
        assert_eq!(calendar::iso_to_epoch_days(1970, 1, 1), 0);
        assert_eq!(calendar::iso_to_epoch_days(2020, 1, 2), 18263);
        assert_eq!(
            calendar::epoch_days_to_iso(18263),
            calendar::IsoDate {
                year: 2020,
                month: 1,
                day: 2
            }
        );
        assert_eq!(calendar::iso_day_of_week(0), 4);
        assert_eq!(
            calendar::iso_day_of_week(calendar::iso_to_epoch_days(2021, 1, 1)),
            5
        );
        assert_eq!(
            calendar::iso_day_of_year(calendar::IsoDate {
                year: 2020,
                month: 12,
                day: 31
            }),
            366
        );
        assert_eq!(
            calendar::iso_week_of_year(calendar::IsoDate {
                year: 2021,
                month: 1,
                day: 1
            }),
            53
        );
        assert_eq!(
            calendar::iso_week_of_year(calendar::IsoDate {
                year: 2020,
                month: 12,
                day: 31
            }),
            53
        );
        assert!(calendar::is_leap_year(2000));
        assert!(!calendar::is_leap_year(2100));
        assert_eq!(calendar::days_in_month(2024, 2), 29);
        assert_eq!(
            calendar::balance_iso_date(2020, 13, 1),
            Some(calendar::IsoDate {
                year: 2021,
                month: 1,
                day: 1
            })
        );
        assert_eq!(
            calendar::parse_iso_date("2020-02-29").map(|d| d.day),
            Some(29)
        );
        assert!(calendar::parse_iso_date("2021-02-29").is_none());
        assert_eq!(
            calendar::parse_iso_time("12:34:56.789").map(|t| (t.hour, t.minute, t.millisecond)),
            Some((12, 34, 789))
        );
        assert!(calendar::parse_iso_time("24:00").is_none());
        assert_eq!(
            calendar::parse_iso_datetime("2020-01-02T03:04:05.006")
                .map(|(d, t)| (d.month, t.second)),
            Some((1, 5))
        );
        let duration =
            calendar::parse_iso_duration("-P1Y2M3W4DT5H6M7.008009010S").expect("duration");
        assert_eq!(duration.years, -1);
        assert_eq!(duration.nanoseconds, -10);
        assert_eq!(
            calendar::format_duration(&duration),
            "-P1Y2M3W4DT5H6M7.00800901S"
        );
        assert_eq!(
            calendar::parse_iso_duration("PT1.5H").map(|d| (d.hours, d.minutes)),
            Some((1, 30))
        );
        assert!(calendar::parse_iso_duration("P").is_none());
    }

    #[test]
    fn plain_date_roundtrip_and_arithmetic() {
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 2, 29).toString()"),
            "2020-02-29"
        );
        assert_eq!(eval("new Temporal.PlainDate(2020, 2, 29).dayOfWeek"), "6");
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 12, 31).dayOfYear"),
            "366"
        );
        assert_eq!(eval("new Temporal.PlainDate(2021, 1, 1).weekOfYear"), "53");
        assert_eq!(eval("new Temporal.PlainDate(2020, 2, 1).daysInMonth"), "29");
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 2, 1).inLeapYear"),
            "true"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 2, 1).calendarId"),
            "iso8601"
        );
        assert_eq!(
            eval("Temporal.PlainDate.from('2020-01-02T03:04:05').toString()"),
            "2020-01-02"
        );
        assert_eq!(
            eval("Temporal.PlainDate.from({ year: 2020, month: 2, day: 30 }).toString()"),
            "2020-02-29"
        );
        assert_eq!(
            eval_err(
                "Temporal.PlainDate.from({ year: 2020, month: 2, day: 30 }, { overflow: 'reject' })"
            ),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 1, 31).with({ month: 2 }).toString()"),
            "2020-02-29"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDate(2020, 1, 1).with({ monthCode: 'M03', day: 5 }).toString()"
            ),
            "2020-03-05"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2021, 1, 31).add({ months: 1 }).toString()"),
            "2021-02-28"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2021, 1, 1).add({ hours: 25 }).toString()"),
            "2021-01-02"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2021, 3, 1).subtract({ days: 1 }).toString()"),
            "2021-02-28"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDate(2021, 1, 1).until('2021-03-01', { largestUnit: 'month' }).toString()"
            ),
            "P2M"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDate(2020, 1, 1).until('2021-02-28', { largestUnit: 'year' }).toString()"
            ),
            "P1Y1M27D"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 1, 1).until('2020-01-15').toString()"),
            "P14D"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 1, 15).since('2020-01-01').toString()"),
            "P14D"
        );
        assert_eq!(
            eval("Temporal.PlainDate.compare('2020-01-01', '2020-01-02')"),
            "-1"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 1, 1).equals('2020-01-01')"),
            "true"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 1, 1).toJSON()"),
            "2020-01-01"
        );
        assert_eq!(
            eval_err("new Temporal.PlainDate(2020, 1, 1).valueOf()"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainDate.from('2020-02-30')"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("Temporal.PlainDate.prototype.year.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainDate(2020, 1, 1)"),
            ErrorKind::TypeError
        );
    }

    #[test]
    fn plain_time_and_datetime() {
        assert_eq!(eval("new Temporal.PlainTime().toString()"), "00:00:00");
        assert_eq!(
            eval("new Temporal.PlainTime(12, 34, 56, 789).toString()"),
            "12:34:56.789"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(1, 2, 3, 4, 5, 6).nanosecond"),
            "6"
        );
        assert_eq!(
            eval("Temporal.PlainTime.from('12:34:56.000001').microsecond"),
            "1"
        );
        assert_eq!(
            eval("Temporal.PlainTime.from({ hour: 12, minute: 30 }).toString()"),
            "12:30:00"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(23, 0).add({ hours: 2 }).toString()"),
            "01:00:00"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(1, 0).subtract({ hours: 2 }).toString()"),
            "23:00:00"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(12, 0).with({ minute: 30 }).toString()"),
            "12:30:00"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(12, 0).until({ hour: 14, minute: 30 }).toString()"),
            "PT2H30M"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(14, 30).since({ hour: 12, minute: 0 }).toString()"),
            "PT2H30M"
        );
        assert_eq!(eval("Temporal.PlainTime.compare('01:00', '02:00')"), "-1");
        assert_eq!(eval("new Temporal.PlainTime(1).equals('01:00:00')"), "true");
        assert_eq!(
            eval_err("new Temporal.PlainTime(24)"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("new Temporal.PlainTime().valueOf()"),
            ErrorKind::TypeError
        );

        assert_eq!(
            eval("new Temporal.PlainDateTime(2020, 1, 2, 3, 4, 5, 6, 7, 8).toString()"),
            "2020-01-02T03:04:05.006007008"
        );
        assert_eq!(
            eval("Temporal.PlainDateTime.from('2020-01-01').toString()"),
            "2020-01-01T00:00:00"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDateTime(2020, 1, 31, 23).add({ months: 1, hours: 2 }).toString()"
            ),
            "2020-03-01T01:00:00"
        );
        assert_eq!(
            eval("new Temporal.PlainDateTime(2020, 3, 1).subtract({ days: 1 }).toString()"),
            "2020-02-29T00:00:00"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDateTime(2020, 1, 1, 10).until('2020-01-02T05:00', { largestUnit: 'day' }).toString()"
            ),
            "PT19H"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDateTime(2020, 1, 1, 10).until('2020-02-01T05:00', { largestUnit: 'month' }).toString()"
            ),
            "P30DT19H"
        );
        assert_eq!(
            eval("new Temporal.PlainDateTime(2020, 1, 1).with({ year: 2021, hour: 5 }).toString()"),
            "2021-01-01T05:00:00"
        );
        assert_eq!(
            eval("new Temporal.PlainDateTime(2020, 1, 1).weekOfYear"),
            "1"
        );
        assert_eq!(
            eval_err("new Temporal.PlainDateTime(2020, 1, 1, 25)"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("new Temporal.PlainDateTime(2020, 1, 1).valueOf()"),
            ErrorKind::TypeError
        );
    }

    #[test]
    fn plain_year_month_and_month_day() {
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2021, 2).toString()"),
            "2021-02"
        );
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2020, 2).daysInMonth"),
            "29"
        );
        assert_eq!(
            eval("Temporal.PlainYearMonth.from('2020-03').toString()"),
            "2020-03"
        );
        assert_eq!(
            eval("Temporal.PlainYearMonth.from({ year: 2020, monthCode: 'M12' }).toString()"),
            "2020-12"
        );
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2020, 1).add({ months: 13 }).toString()"),
            "2021-02"
        );
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2021, 2).subtract({ months: 1 }).toString()"),
            "2021-01"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainYearMonth(2020, 1).until('2021-03', { largestUnit: 'year' }).toString()"
            ),
            "P1Y2M"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainYearMonth(2020, 1).until('2021-03', { largestUnit: 'month' }).toString()"
            ),
            "P14M"
        );
        assert_eq!(
            eval("Temporal.PlainYearMonth.compare('2020-01', '2020-02')"),
            "-1"
        );
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2020, 1).with({ month: 5 }).toString()"),
            "2020-05"
        );
        assert_eq!(
            eval_err("new Temporal.PlainYearMonth(2020, 1).valueOf()"),
            ErrorKind::TypeError
        );

        assert_eq!(
            eval("new Temporal.PlainMonthDay(2, 29).toString()"),
            "02-29"
        );
        assert_eq!(
            eval("Temporal.PlainMonthDay.from('12-25').monthCode"),
            "M12"
        );
        assert_eq!(
            eval("Temporal.PlainMonthDay.from({ month: 2, day: 29 }).toString()"),
            "02-29"
        );
        assert_eq!(
            eval("new Temporal.PlainMonthDay(1, 31).with({ month: 2 }).toString()"),
            "02-29"
        );
        assert_eq!(
            eval("Temporal.PlainMonthDay.compare('01-02', '01-03')"),
            "-1"
        );
        assert_eq!(
            eval("new Temporal.PlainMonthDay(2, 29).equals('02-29')"),
            "true"
        );
        assert_eq!(
            eval_err("Temporal.PlainMonthDay.from('02-30')"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("new Temporal.PlainMonthDay(1, 1).valueOf()"),
            ErrorKind::TypeError
        );
    }

    #[test]
    fn duration_surface() {
        assert_eq!(
            eval("new Temporal.Duration(1, 2, 3, 4, 5, 6, 7, 8, 9, 10).toString()"),
            "P1Y2M3W4DT5H6M7.00800901S"
        );
        assert_eq!(eval("Temporal.Duration.from('PT1H30M').minutes"), "30");
        assert_eq!(eval("Temporal.Duration.from({ hours: 2 }).hours"), "2");
        assert_eq!(eval("Temporal.Duration.from({ hours: 1 }).sign"), "1");
        assert_eq!(eval("Temporal.Duration.from({}).blank"), "true");
        assert_eq!(
            eval("Temporal.Duration.from('PT1H').negated().toString()"),
            "-PT1H"
        );
        assert_eq!(
            eval("Temporal.Duration.from('-PT2H').abs().toString()"),
            "PT2H"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H30M').with({ minutes: 15 }).toString()"),
            "PT1H15M"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H').add({ minutes: 30 }).toString()"),
            "PT1H30M"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H30M').subtract({ minutes: 45 }).toString()"),
            "PT45M"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H').add({ minutes: 90 }).toString()"),
            "PT2H30M"
        );
        assert_eq!(eval("Temporal.Duration.compare('PT1H', 'PT60M')"), "0");
        assert_eq!(eval("Temporal.Duration.compare('PT1H', 'PT2H')"), "-1");
        assert_eq!(
            eval("Temporal.Duration.from('PT90M').round({ largestUnit: 'hour' }).toString()"),
            "PT1H30M"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H30M').round({ smallestUnit: 'hour' }).toString()"),
            "PT2H"
        );
        assert_eq!(
            eval(
                "Temporal.Duration.from('PT1H30M').round({ smallestUnit: 'hour', roundingMode: 'trunc' }).toString()"
            ),
            "PT1H"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H30M').total({ unit: 'hours' })"),
            "1.5"
        );
        assert_eq!(
            eval("Temporal.Duration.from('P1D').total({ unit: 'hours' })"),
            "24"
        );
        assert_eq!(eval("Temporal.Duration.from('PT1H').toJSON()"), "PT1H");
        assert_eq!(
            eval_err("new Temporal.Duration().valueOf()"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.Duration.from('P')"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("new Temporal.Duration(1, -1)"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("new Temporal.Duration(0.5)"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("Temporal.Duration.from({ hours: 1 }).with({ minutes: -1 })"),
            ErrorKind::RangeError
        );
    }

    #[test]
    fn edge_cases_and_negative_controls() {
        assert_eq!(
            eval_err("Temporal.PlainTime.from('2020-01-01')"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("Temporal.PlainTime.prototype.hour.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainDateTime.prototype.year.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainYearMonth.prototype.year.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainMonthDay.prototype.day.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainYearMonth.from('2020-13').toString()"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err("Temporal.PlainMonthDay.from('13-01')"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err(
                "Temporal.PlainDateTime.from({year:2020,month:1,day:1,hour:25},{overflow:'reject'})"
            ),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval_err(
                "new Temporal.PlainDateTime(2020,1,1).with({month:2,day:31},{overflow:'reject'})"
            ),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval("new Temporal.PlainDateTime(2020,2,1).with({month:2,day:31}).day"),
            "29"
        );
        assert_eq!(
            eval("new Temporal.PlainDate(-271821, 4, 19).toString()"),
            "-271821-04-19"
        );
        assert_eq!(
            eval_err("new Temporal.PlainDate(-271821, 4, 18)"),
            ErrorKind::RangeError
        );
        assert_eq!(
            eval("new Temporal.PlainDate(275760, 9, 13).toString()"),
            "+275760-09-13"
        );
        assert_eq!(
            eval_err("new Temporal.PlainDate(275760, 9, 14)"),
            ErrorKind::RangeError
        );
        assert_eq!(eval("new Temporal.PlainDate(2020, 5, 4).dayOfWeek"), "1");
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 1, 1).until('2020-01-05').toString()"),
            "P4D"
        );
        assert_eq!(
            eval("new Temporal.PlainTime(1, 2, 3, 4, 5, 6).toJSON()"),
            "01:02:03.004005006"
        );
        assert_eq!(
            eval("new Temporal.PlainDateTime(2020, 1, 1).toJSON()"),
            "2020-01-01T00:00:00"
        );
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2020, 1).toJSON()"),
            "2020-01"
        );
        assert_eq!(eval("new Temporal.PlainMonthDay(1, 2).toJSON()"), "01-02");
        assert_eq!(
            eval("new Temporal.PlainYearMonth(2020, 1).equals('2020-01')"),
            "true"
        );
        assert_eq!(
            eval("Temporal.PlainYearMonth.compare('2020-01', '2020-01')"),
            "0"
        );
        assert_eq!(
            eval("Temporal.PlainMonthDay.compare('02-29', '03-01')"),
            "-1"
        );
        assert_eq!(
            eval("new Temporal.Duration(1,2,3,4,5,6,7,8,9,10).microseconds"),
            "9"
        );
        assert_eq!(eval("new Temporal.Duration(-1).sign"), "-1");
        assert_eq!(
            eval("Temporal.Duration.from('PT1H').with({minutes:30}).toString()"),
            "PT1H30M"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1.5H').toString()"),
            "PT1H30M"
        );
        assert_eq!(
            eval("Temporal.Duration.compare('P1M', 'P30D', {relativeTo:'2021-01-01'})"),
            "1"
        );
        assert_eq!(
            eval("Temporal.Duration.compare('P1M', 'P28D', {relativeTo:'2021-02-01'})"),
            "0"
        );
        assert_eq!(
            eval("Temporal.Duration.from('PT1H30M').total({unit:'minutes'})"),
            "90"
        );
        assert_eq!(
            eval(
                "Temporal.Duration.from('PT1H40M').round({smallestUnit:'minute',roundingIncrement:30}).toString()"
            ),
            "PT1H30M"
        );
        assert_eq!(
            eval("new Date(0).getTime() + '|' + new Temporal.PlainDate(2020,1,1).year"),
            "0|2020"
        );
        assert_eq!(
            eval_err("Temporal.PlainDate.prototype.calendarId.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDate(2020,1,1).until('2020-01-20',{largestUnit:'week',smallestUnit:'week'}).toString()"
            ),
            "P2W"
        );
        assert_eq!(
            eval(
                "new Temporal.PlainDateTime(2020,1,1,12).until('2020-01-02T06:00',{smallestUnit:'day',roundingMode:'ceil'}).toString()"
            ),
            "P1D"
        );
    }
}
