// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.PlainDate`, `PlainTime`, `PlainDateTime`, `PlainYearMonth` and `PlainMonthDay`.

#[rustfmt::skip]
mod imp {
    use super::super::calendar::{self as cal, DurationRec, IsoDate, IsoTime, RoundingMode, TemporalUnit};
    use super::super::duration::{make_duration, split_time_total, to_temporal_duration};
    use super::super::{
        TAG_DATE, TAG_DATETIME, TAG_MONTH_DAY, TAG_TIME, TAG_YEAR_MONTH, add_constructor, add_getter,
        add_method_len, allocate_instance, instance_slots, intrinsic_proto, make_instance,
        option_constrain, option_string, option_value, to_integer_trunc,
    };
    use crate::builtins::{R, arg, err, sval, to_text};
    use crate::error::ErrorKind;
    use crate::host::HostHooks;
    use crate::value::{ObjectId, Value};
    use crate::vm::{NativeFnPtr, Vm, get_property};
    fn flag(v: bool) -> Value { if v { Value::TRUE } else { Value::FALSE } }  fn date_epoch(d: IsoDate) -> i64 { cal::iso_to_epoch_days(d.year, d.month, d.day) }
    fn require_date(vm: &Vm, value: Value) -> R<IsoDate> {
        let (p, _) = instance_slots(vm, value, TAG_DATE).ok_or_else(|| err(ErrorKind::TypeError, "not a Temporal.PlainDate"))?;
        Ok(cal::epoch_days_to_iso(p))
    }
    fn require_time(vm: &Vm, value: Value) -> R<IsoTime> {
        let (_, n) = instance_slots(vm, value, TAG_TIME).ok_or_else(|| err(ErrorKind::TypeError, "not a Temporal.PlainTime"))?;
        Ok(cal::nanos_to_time(n))
    }
    fn require_datetime(vm: &Vm, value: Value) -> R<(IsoDate, IsoTime)> {
        let (p, s) = instance_slots(vm, value, TAG_DATETIME).ok_or_else(|| err(ErrorKind::TypeError, "not a Temporal.PlainDateTime"))?;
        Ok((cal::epoch_days_to_iso(p), cal::nanos_to_time(s)))
    }
    fn require_year_month(vm: &Vm, value: Value) -> R<(i32, i32)> {
        let (p, _) = instance_slots(vm, value, TAG_YEAR_MONTH).ok_or_else(|| err(ErrorKind::TypeError, "not a Temporal.PlainYearMonth"))?;
        let date = cal::epoch_days_to_iso(p);
        Ok((date.year, date.month))
    }
    fn require_month_day(vm: &Vm, value: Value) -> R<(i32, i32)> {
        let (m, d) = instance_slots(vm, value, TAG_MONTH_DAY).ok_or_else(|| err(ErrorKind::TypeError, "not a Temporal.PlainMonthDay"))?;
        Ok((m as i32, d as i32))
    }
    fn new_date(vm: &mut Vm, date: IsoDate) -> R<Value> {
        let proto = intrinsic_proto(vm, "PlainDate")?;
        Ok(make_instance(vm, proto, TAG_DATE, date_epoch(date), 0))
    }
    fn new_time(vm: &mut Vm, time: IsoTime) -> R<Value> {
        let proto = intrinsic_proto(vm, "PlainTime")?;
        Ok(make_instance(vm, proto, TAG_TIME, 0, cal::time_to_nanos(time)))
    }
    fn new_datetime(vm: &mut Vm, date: IsoDate, time: IsoTime) -> R<Value> {
        let proto = intrinsic_proto(vm, "PlainDateTime")?;
        Ok(make_instance(vm, proto, TAG_DATETIME, date_epoch(date), cal::time_to_nanos(time)))
    }
    fn new_year_month(vm: &mut Vm, year: i32, month: i32) -> R<Value> {
        let proto = intrinsic_proto(vm, "PlainYearMonth")?;
        Ok(make_instance(vm, proto, TAG_YEAR_MONTH, cal::iso_to_epoch_days(year, month, 1), 0))
    }
    fn new_month_day(vm: &mut Vm, month: i32, day: i32) -> R<Value> {
        let proto = intrinsic_proto(vm, "PlainMonthDay")?;
        Ok(make_instance(vm, proto, TAG_MONTH_DAY, i64::from(month), i64::from(day)))
    }
    fn new_duration_rec(vm: &mut Vm, duration: DurationRec) -> R<Value> {
        let proto = intrinsic_proto(vm, "Duration")?;
        Ok(make_duration(vm, proto, duration))
    }
    fn check_calendar(vm: &mut Vm, value: Value) -> R<()> {
        if value.is_undefined() { return Ok(()); }
        if let Some(string) = value.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(string);
            if text.eq_ignore_ascii_case("iso8601") { return Ok(()); }
            return Err(err(ErrorKind::RangeError, "unsupported calendar"));
        }
        Err(err(ErrorKind::TypeError, "calendar must be a string"))
    }
    fn check_calendar_property(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value) -> R<()> {
        let atom = vm.atoms.intern("calendar");
        let value = get_property(vm, host, object, atom)?;
        check_calendar(vm, value)
    }
    fn int_property(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value, name: &str) -> R<Option<i64>> {
        let atom = vm.atoms.intern(name);
        let value = get_property(vm, host, object, atom)?;
        if value.is_undefined() { Ok(None) } else { Ok(Some(to_integer_trunc(vm, value)?)) }
    }
    fn read_month(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value, required: bool) -> R<Option<i64>> {
        let month_atom = vm.atoms.intern("month");
        let month_value = get_property(vm, host, object, month_atom)?;
        let code_atom = vm.atoms.intern("monthCode");
        let code_value = get_property(vm, host, object, code_atom)?;
        let month = if month_value.is_undefined() { None } else { Some(to_integer_trunc(vm, month_value)?) };
        let code_month = if code_value.is_undefined() {
            None
        } else {
            let text = to_text(vm, code_value)?;
            Some(cal::parse_month_code(&text).ok_or_else(|| err(ErrorKind::RangeError, "invalid monthCode"))? as i64)
        };
        match (month, code_month) {
            (Some(left), Some(right)) => {
                if left != right { return Err(err(ErrorKind::RangeError, "month and monthCode disagree")); }
                Ok(Some(left))
            }
            (Some(value), None) | (None, Some(value)) => Ok(Some(value)),
            (None, None) if required => Err(err(ErrorKind::RangeError, "missing month or monthCode")),
            (None, None) => Ok(None),
        }
    }
    fn read_date_fields(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value, base: Option<IsoDate>, constrain: bool) -> R<IsoDate> {
        let year = match int_property(vm, host, object, "year")? {
            Some(value) => value,
            None => i64::from(base.ok_or_else(|| err(ErrorKind::RangeError, "missing year"))?.year),
        };
        let month = match read_month(vm, host, object, base.is_none())? {
            Some(value) => value,
            None => i64::from(base.ok_or_else(|| err(ErrorKind::RangeError, "missing month"))?.month),
        };
        let day = match int_property(vm, host, object, "day")? {
            Some(value) => value,
            None => i64::from(base.ok_or_else(|| err(ErrorKind::RangeError, "missing day"))?.day),
        };
        check_calendar_property(vm, host, object)?;
        cal::regulate_iso_date(year, month, day, constrain).ok_or_else(|| err(ErrorKind::RangeError, "invalid date"))
    }
    fn read_time_fields(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value, base: Option<IsoTime>, constrain: bool) -> R<IsoTime> {
        let start = base.unwrap_or_default();
        let mut values = [i64::from(start.hour), i64::from(start.minute), i64::from(start.second),
            i64::from(start.millisecond), i64::from(start.microsecond), i64::from(start.nanosecond)];
        for (index, name) in ["hour", "minute", "second", "millisecond", "microsecond", "nanosecond"].iter().enumerate() {
            if let Some(value) = int_property(vm, host, object, name)? { values[index] = value; }
        }
        let limits = [23i64, 59, 59, 999, 999, 999];
        if constrain {
            for (value, limit) in values.iter_mut().zip(limits) { *value = (*value).clamp(0, limit); }
        } else if values.iter().zip(limits).any(|(&value, limit)| value < 0 || value > limit) {
            return Err(err(ErrorKind::RangeError, "invalid time"));
        }
        Ok(IsoTime { hour: values[0] as i32, minute: values[1] as i32, second: values[2] as i32,
            millisecond: values[3] as i32, microsecond: values[4] as i32, nanosecond: values[5] as i32 })
    }
    fn parse_iso_datetime_date(vm: &mut Vm, value: Value) -> Option<IsoDate> {
        let string = value.as_string()?;
        let text = vm.heap.strings.to_rust_string_lossy(string);
        cal::parse_iso_datetime(&text).map(|(date, _)| date)
    }
    fn to_date(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, options: Value) -> R<IsoDate> {
        if let Some((primary, _)) = instance_slots(vm, value, TAG_DATE).or_else(|| instance_slots(vm, value, TAG_DATETIME)) {
            return Ok(cal::epoch_days_to_iso(primary));
        }
        if value.as_string().is_some() {
            return parse_iso_datetime_date(vm, value).ok_or_else(|| err(ErrorKind::RangeError, "invalid date string"));
        }
        if !value.is_object() { return Err(err(ErrorKind::TypeError, "invalid date value")); }
        let constrain = option_constrain(vm, host, options)?;
        read_date_fields(vm, host, value, None, constrain)
    }
    fn to_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<IsoTime> {
        if let Some((_, nanos)) = instance_slots(vm, value, TAG_TIME).or_else(|| instance_slots(vm, value, TAG_DATETIME)) {
            return Ok(cal::nanos_to_time(nanos));
        }
        if let Some(string) = value.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(string);
            if let Some(time) = cal::parse_iso_time(&text) { return Ok(time); }
            if text.contains(['T', 't']) && let Some((_, time)) = cal::parse_iso_datetime(&text) { return Ok(time); }
            return Err(err(ErrorKind::RangeError, "invalid time string"));
        }
        if !value.is_object() { return Err(err(ErrorKind::TypeError, "invalid time value")); }
        read_time_fields(vm, host, value, None, false)
    }
    fn to_datetime(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, options: Value) -> R<(IsoDate, IsoTime)> {
        if let Some((primary, secondary)) = instance_slots(vm, value, TAG_DATETIME) {
            return Ok((cal::epoch_days_to_iso(primary), cal::nanos_to_time(secondary)));
        }
        if let Some((primary, _)) = instance_slots(vm, value, TAG_DATE) {
            return Ok((cal::epoch_days_to_iso(primary), IsoTime::default()));
        }
        if let Some(string) = value.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(string);
            return cal::parse_iso_datetime(&text).ok_or_else(|| err(ErrorKind::RangeError, "invalid date-time string"));
        }
        if !value.is_object() { return Err(err(ErrorKind::TypeError, "invalid date-time value")); }
        let constrain = option_constrain(vm, host, options)?;
        let date = read_date_fields(vm, host, value, None, constrain)?;
        let time = read_time_fields(vm, host, value, Some(IsoTime::default()), constrain)?;
        Ok((date, time))
    }
    pub(crate) fn relative_date_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<(IsoDate, IsoTime)> {
        to_datetime(vm, host, value, Value::UNDEFINED)
    }
    fn parse_two_digits(text: &str) -> Option<(i32, &str)> {
        let bytes = text.as_bytes();
        if bytes.len() < 2 || !bytes[..2].iter().all(u8::is_ascii_digit) { return None; }
        Some((i32::from(bytes[0] - b'0') * 10 + i32::from(bytes[1] - b'0'), &text[2..]))
    }
    fn strip_annotation(text: &str) -> &str {
        match text.find('[') { Some(index) => &text[..index], None => text }
    }
    fn parse_year_month_string(text: &str) -> Option<(i32, i32)> {
        if let Some(date) = cal::parse_iso_date(text) { return Some((date.year, date.month)); }
        let candidate = format!("{}-01", strip_annotation(text));
        if let Some(index) = text.find('[') {
            let candidate = format!("{candidate}{}", &text[index..]);
            return cal::parse_iso_date(&candidate).map(|d| (d.year, d.month));
        }
        cal::parse_iso_date(&candidate).map(|d| (d.year, d.month))
    }
    fn parse_month_day_string(text: &str) -> Option<(i32, i32)> {
        if let Some(date) = cal::parse_iso_date(text) { return Some((date.month, date.day)); }
        let core = strip_annotation(text);
        let core = core.strip_prefix("--").unwrap_or(core);
        let (month, rest) = parse_two_digits(core)?;
        let rest = rest.strip_prefix('-')?;
        let (day, rest) = parse_two_digits(rest)?;
        if !rest.is_empty() || !(1..=12).contains(&month) { return None; }
        (day >= 1 && day <= cal::days_in_month(1972, month)).then_some((month, day))
    }
    fn to_year_month(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, options: Value) -> R<(i32, i32)> {
        if let Some((primary, _)) = instance_slots(vm, value, TAG_YEAR_MONTH)
            .or_else(|| instance_slots(vm, value, TAG_DATE))
            .or_else(|| instance_slots(vm, value, TAG_DATETIME).map(|(primary, _)| (primary, 0)))
        {
            let date = cal::epoch_days_to_iso(primary);
            return Ok((date.year, date.month));
        }
        if let Some(string) = value.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(string);
            return parse_year_month_string(&text).ok_or_else(|| err(ErrorKind::RangeError, "invalid year-month string"));
        }
        if !value.is_object() { return Err(err(ErrorKind::TypeError, "invalid year-month value")); }
        let constrain = option_constrain(vm, host, options)?;
        let year = int_property(vm, host, value, "year")?.ok_or_else(|| err(ErrorKind::RangeError, "missing year"))?;
        let month = read_month(vm, host, value, true)?.unwrap_or(1);
        check_calendar_property(vm, host, value)?;
        let month = if constrain { month.clamp(1, 12) } else { month };
        let date = cal::regulate_iso_date(year, month, 1, constrain)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid year-month"))?;
        Ok((date.year, date.month))
    }
    fn to_month_day(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, options: Value) -> R<(i32, i32)> {
        if let Some((month, day)) = instance_slots(vm, value, TAG_MONTH_DAY) {
            return Ok((month as i32, day as i32));
        }
        if let Some((primary, _)) = instance_slots(vm, value, TAG_DATE)
            .or_else(|| instance_slots(vm, value, TAG_DATETIME).map(|(primary, _)| (primary, 0)))
        {
            let date = cal::epoch_days_to_iso(primary);
            return Ok((date.month, date.day));
        }
        if let Some(string) = value.as_string() {
            let text = vm.heap.strings.to_rust_string_lossy(string);
            return parse_month_day_string(&text).ok_or_else(|| err(ErrorKind::RangeError, "invalid month-day string"));
        }
        if !value.is_object() { return Err(err(ErrorKind::TypeError, "invalid month-day value")); }
        let constrain = option_constrain(vm, host, options)?;
        let month = read_month(vm, host, value, true)?.unwrap_or(1);
        let day = int_property(vm, host, value, "day")?.ok_or_else(|| err(ErrorKind::RangeError, "missing day"))?;
        check_calendar_property(vm, host, value)?;
        let year = int_property(vm, host, value, "year")?.unwrap_or(1972);
        let date = cal::regulate_iso_date(year, month, day, constrain)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid month-day"))?;
        let date = cal::regulate_iso_date(1972, i64::from(date.month), i64::from(date.day), constrain)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid month-day"))?;
        Ok((date.month, date.day))
    }
    fn negated_fields(duration: DurationRec, subtract: bool) -> DurationRec {
        if subtract { cal::negate_duration(&duration) } else { duration }
    }
    fn date_add(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, date: IsoDate, duration: Value, subtract: bool) -> R<IsoDate> {
        let duration = negated_fields(to_temporal_duration(vm, host, duration)?, subtract);
        let time_days = (cal::total_time_nanos(&duration) / i128::from(cal::NS_PER_DAY)) as i64;
        let days = duration.days.checked_add(time_days).ok_or_else(|| err(ErrorKind::RangeError, "duration out of range"))?;
        cal::add_iso_date(date, duration.years, duration.months, duration.weeks, days)
            .ok_or_else(|| err(ErrorKind::RangeError, "resulting date out of range"))
    }
    fn datetime_add(date: IsoDate, time: IsoTime, duration: DurationRec) -> R<(IsoDate, IsoTime)> {
        let added = cal::add_iso_date(date, duration.years, duration.months, duration.weeks, duration.days)
            .ok_or_else(|| err(ErrorKind::RangeError, "resulting date out of range"))?;
        let total = i128::from(cal::time_to_nanos(time)) + cal::total_time_nanos(&duration);
        let carry = i64::try_from(total.div_euclid(i128::from(cal::NS_PER_DAY)))
            .map_err(|_| err(ErrorKind::RangeError, "out of range"))?;
        let remainder = total.rem_euclid(i128::from(cal::NS_PER_DAY));
        let final_date = cal::add_iso_date(added, 0, 0, 0, carry)
            .ok_or_else(|| err(ErrorKind::RangeError, "resulting date out of range"))?;
        Ok((final_date, cal::nanos_to_time(remainder as i64)))
    }
    fn months_between_dates(start: IsoDate, end: IsoDate) -> i64 {
        let mut months = i64::from(end.year - start.year) * 12 + i64::from(end.month - start.month);
        if let Some(candidate) = cal::add_iso_date(start, 0, months, 0, 0)
            && date_epoch(candidate) > date_epoch(end)
        {
            months -= 1;
        }
        months
    }
    fn date_difference(start: IsoDate, end: IsoDate, largest: TemporalUnit) -> R<DurationRec> {
        let total_days = date_epoch(end) - date_epoch(start);
        if total_days == 0 { return Ok(DurationRec::default()); }
        let mut fields = [0i64; 10];
        match largest {
            TemporalUnit::Year | TemporalUnit::Month => {
                let sign = if total_days >= 0 { 1 } else { -1 };
                let (early, late) = if sign > 0 { (start, end) } else { (end, start) };
                let mut months = months_between_dates(early, late);
                let mut candidate = cal::add_iso_date(early, 0, months, 0, 0)
                    .ok_or_else(|| err(ErrorKind::RangeError, "diff out of range"))?;
                if date_epoch(candidate) > date_epoch(late) {
                    months -= 1;
                    candidate = cal::add_iso_date(early, 0, months, 0, 0)
                        .ok_or_else(|| err(ErrorKind::RangeError, "diff out of range"))?;
                }
                if largest == TemporalUnit::Year {
                    fields[0] = (months / 12) * sign;
                    fields[1] = (months % 12) * sign;
                } else {
                    fields[1] = months * sign;
                }
                fields[3] = (date_epoch(late) - date_epoch(candidate)) * sign;
            }
            TemporalUnit::Week => { fields[2] = total_days / 7; fields[3] = total_days % 7; }
            TemporalUnit::Day => fields[3] = total_days,
            _ => return Err(err(ErrorKind::RangeError, "invalid date unit")),
        }
        Ok(DurationRec::from_array(fields))
    }
    #[derive(Clone, Copy)]
    struct DiffOptions { largest: TemporalUnit, smallest: TemporalUnit, increment: i64, mode: RoundingMode }
    fn diff_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, options: Value,
        default_largest: TemporalUnit, default_smallest: TemporalUnit, min_largest: TemporalUnit) -> R<DiffOptions>
    {
        let largest_opt = option_string(vm, host, options, "largestUnit")?;
        let largest = match largest_opt.as_deref() {
            None | Some("auto") => default_largest,
            Some(text) => TemporalUnit::parse(text).ok_or_else(|| err(ErrorKind::RangeError, "invalid largestUnit"))?,
        };
        if largest.rank() < min_largest.rank() { return Err(err(ErrorKind::RangeError, "unit out of range")); }
        let smallest = match option_string(vm, host, options, "smallestUnit")? {
            None => default_smallest,
            Some(text) => TemporalUnit::parse(&text).ok_or_else(|| err(ErrorKind::RangeError, "invalid smallestUnit"))?,
        };
        if smallest.rank() < largest.rank() || smallest.rank() < min_largest.rank() {
            return Err(err(ErrorKind::RangeError, "unit out of range"));
        }
        let increment_value = option_value(vm, host, options, "roundingIncrement")?;
        let increment = if increment_value.is_undefined() { 1 } else { to_integer_trunc(vm, increment_value)? };
        if !(1..=1_000_000_000).contains(&increment) { return Err(err(ErrorKind::RangeError, "invalid roundingIncrement")); }
        let mode = match option_string(vm, host, options, "roundingMode")?.as_deref() {
            None => RoundingMode::Trunc,
            Some(text) => RoundingMode::parse(text).ok_or_else(|| err(ErrorKind::RangeError, "invalid roundingMode"))?,
        };
        Ok(DiffOptions { largest, smallest, increment, mode })
    }
    fn date_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, start: IsoDate, end: IsoDate, options: Value, negate: bool) -> R<Value> {
        let opts = diff_options(vm, host, options, TemporalUnit::Day, TemporalUnit::Day, TemporalUnit::Year)?;
        if !matches!(opts.largest, TemporalUnit::Year | TemporalUnit::Month | TemporalUnit::Week | TemporalUnit::Day)
            || opts.smallest.rank() > TemporalUnit::Day.rank()
        {
            return Err(err(ErrorKind::RangeError, "invalid date unit"));
        }
        let mut result = date_difference(start, end, opts.largest)?;
        if opts.smallest == TemporalUnit::Week && opts.largest == TemporalUnit::Week {
            let total = date_epoch(end) - date_epoch(start);
            let rounded = cal::round_to_increment(i128::from(total), i128::from(opts.increment) * 7, opts.mode);
            let rounded = i64::try_from(rounded).map_err(|_| err(ErrorKind::RangeError, "diff out of range"))?;
            let adjusted = cal::add_iso_date(start, 0, 0, 0, rounded)
                .ok_or_else(|| err(ErrorKind::RangeError, "diff out of range"))?;
            result = date_difference(start, adjusted, opts.largest)?;
        }
        if negate { result = cal::negate_duration(&result); }
        new_duration_rec(vm, result)
    }
    fn time_until(start: IsoTime, end: IsoTime, opts: DiffOptions) -> R<DurationRec> {
        if !opts.largest.is_time() || !opts.smallest.is_time() {
            return Err(err(ErrorKind::RangeError, "invalid time unit"));
        }
        let mut total = i128::from(cal::time_to_nanos(end) - cal::time_to_nanos(start));
        if opts.smallest != TemporalUnit::Nanosecond || opts.increment != 1 {
            let unit_ns = opts.smallest.nanos_per().ok_or_else(|| err(ErrorKind::RangeError, "invalid time unit"))?;
            total = cal::round_to_increment(total, unit_ns * i128::from(opts.increment), opts.mode);
        }
        split_time_total(total, opts.largest)
    }
    fn epoch_nanos(date: IsoDate, time: IsoTime) -> i128 {
        i128::from(date_epoch(date)) * i128::from(cal::NS_PER_DAY) + i128::from(cal::time_to_nanos(time))
    }
    fn datetime_from_nanos(nanos: i128) -> R<(IsoDate, IsoTime)> {
        let day = i64::try_from(nanos.div_euclid(i128::from(cal::NS_PER_DAY)))
            .map_err(|_| err(ErrorKind::RangeError, "out of range"))?;
        let rem = nanos.rem_euclid(i128::from(cal::NS_PER_DAY));
        if !(cal::MIN_EPOCH_DAY..=cal::MAX_EPOCH_DAY).contains(&day) {
            return Err(err(ErrorKind::RangeError, "out of range"));
        }
        Ok((cal::epoch_days_to_iso(day), cal::nanos_to_time(rem as i64)))
    }
    fn datetime_until(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, start: (IsoDate, IsoTime), end: (IsoDate, IsoTime), options: Value) -> R<DurationRec> {
        let opts = diff_options(vm, host, options, TemporalUnit::Day, TemporalUnit::Nanosecond, TemporalUnit::Year)?;
        let mut total = epoch_nanos(end.0, end.1) - epoch_nanos(start.0, start.1);
        let unit_ns = match opts.smallest {
            TemporalUnit::Microsecond => Some(1_000i128), TemporalUnit::Millisecond => Some(1_000_000),
            TemporalUnit::Day => Some(i128::from(cal::NS_PER_DAY)), TemporalUnit::Week => Some(i128::from(cal::NS_PER_DAY) * 7),
            unit => unit.nanos_per(),
        };
        if (opts.smallest != TemporalUnit::Nanosecond || opts.increment != 1) && let Some(unit_ns) = unit_ns {
            total = cal::round_to_increment(total, unit_ns * i128::from(opts.increment), opts.mode);
        }
        if opts.largest.is_time() { return split_time_total(total, opts.largest); }
        if total == 0 { return Ok(DurationRec::default()); }
        let sign = if total > 0 { 1i64 } else { -1i64 };
        let target = datetime_from_nanos(epoch_nanos(start.0, start.1) + total)?;
        let (early, late) = if total > 0 { (start, target) } else { (target, start) };
        let positive = epoch_nanos(late.0, late.1) - epoch_nanos(early.0, early.1);
        let mut fields = [0i64; 10];
        if matches!(opts.largest, TemporalUnit::Week | TemporalUnit::Day) {
            let days = positive / i128::from(cal::NS_PER_DAY);
            let rem = positive % i128::from(cal::NS_PER_DAY);
            if opts.largest == TemporalUnit::Week {
                fields[2] = i64::try_from(days / 7).map_err(|_| err(ErrorKind::RangeError, "out of range"))?;
                fields[3] = i64::try_from(days % 7).map_err(|_| err(ErrorKind::RangeError, "out of range"))?;
            } else {
                fields[3] = i64::try_from(days).map_err(|_| err(ErrorKind::RangeError, "out of range"))?;
            }
            let time = split_time_total(rem, TemporalUnit::Hour)?.to_array();
            fields[4..10].copy_from_slice(&time[4..10]);
        } else {
            let time_diff = i128::from(cal::time_to_nanos(late.1)) - i128::from(cal::time_to_nanos(early.1));
            let (adjusted_end, rem_time) = if time_diff < 0 {
                (cal::epoch_days_to_iso(date_epoch(late.0) - 1), time_diff + i128::from(cal::NS_PER_DAY))
            } else {
                (late.0, time_diff)
            };
            fields = date_difference(early.0, adjusted_end, opts.largest)?.to_array();
            let time = split_time_total(rem_time, TemporalUnit::Hour)?.to_array();
            fields[4..10].copy_from_slice(&time[4..10]);
        }
        let mut signed = [0i64; 10];
        for (slot, value) in signed.iter_mut().zip(fields) { *slot = value * sign; }
        let result = DurationRec::from_array(signed);
        if !cal::is_valid_duration(&result) { return Err(err(ErrorKind::RangeError, "invalid duration result")); }
        Ok(result)
    }
    macro_rules! getter {
        ($name:ident, |$vm:ident, $this:ident| $expr:expr) => { fn $name($vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, $this: Value, _args: &[Value]) -> R<Value> { Ok($expr) } };
    }
    getter!(date_year, |vm, this| Value::from_i32(require_date(vm, this)?.year));
    getter!(date_month, |vm, this| Value::from_i32(require_date(vm, this)?.month));
    getter!(date_day, |vm, this| Value::from_i32(require_date(vm, this)?.day));
    getter!(date_month_code, |vm, this| sval(vm, &cal::format_month_code(require_date(vm, this)?.month)));
    getter!(date_day_of_week, |vm, this| Value::from_i32(cal::iso_day_of_week(date_epoch(require_date(vm, this)?))));
    getter!(date_day_of_year, |vm, this| Value::from_i32(cal::iso_day_of_year(require_date(vm, this)?)));
    getter!(date_week_of_year, |vm, this| Value::from_i32(cal::iso_week_of_year(require_date(vm, this)?)));
    getter!(date_days_in_month, |vm, this| { let d = require_date(vm, this)?; Value::from_i32(cal::days_in_month(d.year, d.month)) });
    getter!(date_days_in_year, |vm, this| Value::from_i32(cal::days_in_year(require_date(vm, this)?.year)));
    getter!(date_in_leap_year, |vm, this| flag(cal::is_leap_year(require_date(vm, this)?.year)));
    getter!(time_hour, |vm, this| Value::from_i32(require_time(vm, this)?.hour));
    getter!(time_minute, |vm, this| Value::from_i32(require_time(vm, this)?.minute));
    getter!(time_second, |vm, this| Value::from_i32(require_time(vm, this)?.second));
    getter!(time_millisecond, |vm, this| Value::from_i32(require_time(vm, this)?.millisecond));
    getter!(time_microsecond, |vm, this| Value::from_i32(require_time(vm, this)?.microsecond));
    getter!(time_nanosecond, |vm, this| Value::from_i32(require_time(vm, this)?.nanosecond));
    getter!(datetime_year, |vm, this| Value::from_i32(require_datetime(vm, this)?.0.year));
    getter!(datetime_month, |vm, this| Value::from_i32(require_datetime(vm, this)?.0.month));
    getter!(datetime_day, |vm, this| Value::from_i32(require_datetime(vm, this)?.0.day));
    getter!(datetime_month_code, |vm, this| sval(vm, &cal::format_month_code(require_datetime(vm, this)?.0.month)));
    getter!(datetime_day_of_week, |vm, this| Value::from_i32(cal::iso_day_of_week(date_epoch(require_datetime(vm, this)?.0))));
    getter!(datetime_day_of_year, |vm, this| Value::from_i32(cal::iso_day_of_year(require_datetime(vm, this)?.0)));
    getter!(datetime_week_of_year, |vm, this| Value::from_i32(cal::iso_week_of_year(require_datetime(vm, this)?.0)));
    getter!(datetime_days_in_month, |vm, this| { let d = require_datetime(vm, this)?.0; Value::from_i32(cal::days_in_month(d.year, d.month)) });
    getter!(datetime_days_in_year, |vm, this| Value::from_i32(cal::days_in_year(require_datetime(vm, this)?.0.year)));
    getter!(datetime_in_leap_year, |vm, this| flag(cal::is_leap_year(require_datetime(vm, this)?.0.year)));
    getter!(datetime_hour, |vm, this| Value::from_i32(require_datetime(vm, this)?.1.hour));
    getter!(datetime_minute, |vm, this| Value::from_i32(require_datetime(vm, this)?.1.minute));
    getter!(datetime_second, |vm, this| Value::from_i32(require_datetime(vm, this)?.1.second));
    getter!(datetime_millisecond, |vm, this| Value::from_i32(require_datetime(vm, this)?.1.millisecond));
    getter!(datetime_microsecond, |vm, this| Value::from_i32(require_datetime(vm, this)?.1.microsecond));
    getter!(datetime_nanosecond, |vm, this| Value::from_i32(require_datetime(vm, this)?.1.nanosecond));
    getter!(ym_year, |vm, this| Value::from_i32(require_year_month(vm, this)?.0));
    getter!(ym_month, |vm, this| Value::from_i32(require_year_month(vm, this)?.1));
    getter!(ym_month_code, |vm, this| sval(vm, &cal::format_month_code(require_year_month(vm, this)?.1)));
    getter!(ym_days_in_month, |vm, this| { let (y, m) = require_year_month(vm, this)?; Value::from_i32(cal::days_in_month(y, m)) });
    getter!(ym_days_in_year, |vm, this| Value::from_i32(cal::days_in_year(require_year_month(vm, this)?.0)));
    getter!(ym_in_leap_year, |vm, this| flag(cal::is_leap_year(require_year_month(vm, this)?.0)));
    getter!(md_month, |vm, this| Value::from_i32(require_month_day(vm, this)?.0));
    getter!(md_day, |vm, this| Value::from_i32(require_month_day(vm, this)?.1));
    getter!(md_month_code, |vm, this| sval(vm, &cal::format_month_code(require_month_day(vm, this)?.0)));
    fn date_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> { require_date(vm, this)?; Ok(sval(vm, "iso8601")) }
    fn datetime_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> { require_datetime(vm, this)?; Ok(sval(vm, "iso8601")) }
    fn year_month_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> { require_year_month(vm, this)?; Ok(sval(vm, "iso8601")) }
    fn month_day_calendar_id(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> { require_month_day(vm, this)?; Ok(sval(vm, "iso8601")) }
    fn value_of(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> { Err(err(ErrorKind::TypeError, "Cannot convert a Temporal object to a primitive value")) }
    fn require_fields(value: Value) -> R<Value> { if value.is_object() { Ok(value) } else { Err(err(ErrorKind::TypeError, "fields must be an object")) } }
    fn time_arg(vm: &mut Vm, args: &[Value], index: usize) -> R<i32> {
        let value = arg(args, index);
        if value.is_undefined() { return Ok(0); }
        i32::try_from(to_integer_trunc(vm, value)?).map_err(|_| err(ErrorKind::RangeError, "time field out of range"))
    }
    fn date_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let year = to_integer_trunc(vm, arg(args, 0))?;
        let month = to_integer_trunc(vm, arg(args, 1))?;
        let day = to_integer_trunc(vm, arg(args, 2))?;
        check_calendar(vm, arg(args, 3))?;
        let date = cal::regulate_iso_date(year, month, day, false).ok_or_else(|| err(ErrorKind::RangeError, "invalid date"))?;
        allocate_instance(vm, host, this, date_ctor, "PlainDate", (TAG_DATE, date_epoch(date), 0))
    }
    fn time_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let time = IsoTime { hour: time_arg(vm, args, 0)?, minute: time_arg(vm, args, 1)?, second: time_arg(vm, args, 2)?,
            millisecond: time_arg(vm, args, 3)?, microsecond: time_arg(vm, args, 4)?, nanosecond: time_arg(vm, args, 5)? };
        let time = cal::validate_iso_time(time).ok_or_else(|| err(ErrorKind::RangeError, "invalid time"))?;
        allocate_instance(vm, host, this, time_ctor, "PlainTime", (TAG_TIME, 0, cal::time_to_nanos(time)))
    }
    fn datetime_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let year = to_integer_trunc(vm, arg(args, 0))?;
        let month = to_integer_trunc(vm, arg(args, 1))?;
        let day = to_integer_trunc(vm, arg(args, 2))?;
        let time = IsoTime { hour: time_arg(vm, args, 3)?, minute: time_arg(vm, args, 4)?, second: time_arg(vm, args, 5)?,
            millisecond: time_arg(vm, args, 6)?, microsecond: time_arg(vm, args, 7)?, nanosecond: time_arg(vm, args, 8)? };
        check_calendar(vm, arg(args, 9))?;
        let date = cal::regulate_iso_date(year, month, day, false).ok_or_else(|| err(ErrorKind::RangeError, "invalid date"))?;
        let time = cal::validate_iso_time(time).ok_or_else(|| err(ErrorKind::RangeError, "invalid time"))?;
        allocate_instance(vm, host, this, datetime_ctor, "PlainDateTime", (TAG_DATETIME, date_epoch(date), cal::time_to_nanos(time)))
    }
    fn year_month_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let year = to_integer_trunc(vm, arg(args, 0))?;
        let month = to_integer_trunc(vm, arg(args, 1))?;
        check_calendar(vm, arg(args, 2))?;
        let date = cal::regulate_iso_date(year, month, 1, false).ok_or_else(|| err(ErrorKind::RangeError, "invalid year-month"))?;
        allocate_instance(vm, host, this, year_month_ctor, "PlainYearMonth", (TAG_YEAR_MONTH, date_epoch(date), 0))
    }
    fn month_day_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let month = to_integer_trunc(vm, arg(args, 0))?;
        let day = to_integer_trunc(vm, arg(args, 1))?;
        check_calendar(vm, arg(args, 2))?;
        let reference = if arg(args, 3).is_undefined() { 1972 } else { to_integer_trunc(vm, arg(args, 3))? };
        let date = cal::regulate_iso_date(reference, month, day, false).ok_or_else(|| err(ErrorKind::RangeError, "invalid month-day"))?;
        let date = cal::regulate_iso_date(1972, i64::from(date.month), i64::from(date.day), true)
            .ok_or_else(|| err(ErrorKind::RangeError, "invalid month-day"))?;
        allocate_instance(vm, host, this, month_day_ctor, "PlainMonthDay", (TAG_MONTH_DAY, i64::from(date.month), i64::from(date.day)))
    }
    fn date_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let date = to_date(vm, host, arg(args, 0), arg(args, 1))?;
        new_date(vm, date)
    }
    fn time_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let time = to_time(vm, host, arg(args, 0))?;
        new_time(vm, time)
    }
    fn datetime_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let (date, time) = to_datetime(vm, host, arg(args, 0), arg(args, 1))?;
        new_datetime(vm, date, time)
    }
    fn year_month_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let (year, month) = to_year_month(vm, host, arg(args, 0), arg(args, 1))?;
        new_year_month(vm, year, month)
    }
    fn month_day_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let (month, day) = to_month_day(vm, host, arg(args, 0), arg(args, 1))?;
        new_month_day(vm, month, day)
    }
    fn date_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let base = require_date(vm, this)?;
        let fields = require_fields(arg(args, 0))?;
        let constrain = option_constrain(vm, host, arg(args, 1))?;
        let date = read_date_fields(vm, host, fields, Some(base), constrain)?;
        new_date(vm, date)
    }
    fn time_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let base = require_time(vm, this)?;
        let fields = require_fields(arg(args, 0))?;
        let constrain = option_constrain(vm, host, arg(args, 1))?;
        let time = read_time_fields(vm, host, fields, Some(base), constrain)?;
        new_time(vm, time)
    }
    fn datetime_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let (base_date, base_time) = require_datetime(vm, this)?;
        let fields = require_fields(arg(args, 0))?;
        let constrain = option_constrain(vm, host, arg(args, 1))?;
        let date = read_date_fields(vm, host, fields, Some(base_date), constrain)?;
        let time = read_time_fields(vm, host, fields, Some(base_time), constrain)?;
        new_datetime(vm, date, time)
    }
    fn year_month_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let (base_year, base_month) = require_year_month(vm, this)?;
        let fields = require_fields(arg(args, 0))?;
        let constrain = option_constrain(vm, host, arg(args, 1))?;
        let year = int_property(vm, host, fields, "year")?.unwrap_or(i64::from(base_year));
        let month = read_month(vm, host, fields, false)?.unwrap_or(i64::from(base_month));
        check_calendar_property(vm, host, fields)?;
        let date = cal::regulate_iso_date(year, month, 1, constrain).ok_or_else(|| err(ErrorKind::RangeError, "invalid year-month"))?;
        new_year_month(vm, date.year, date.month)
    }
    fn month_day_with(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let (base_month, base_day) = require_month_day(vm, this)?;
        let fields = require_fields(arg(args, 0))?;
        let constrain = option_constrain(vm, host, arg(args, 1))?;
        let month = read_month(vm, host, fields, false)?.unwrap_or(i64::from(base_month));
        let day = int_property(vm, host, fields, "day")?.unwrap_or(i64::from(base_day));
        check_calendar_property(vm, host, fields)?;
        let date = cal::regulate_iso_date(1972, month, day, constrain).ok_or_else(|| err(ErrorKind::RangeError, "invalid month-day"))?;
        new_month_day(vm, date.month, date.day)
    }
    fn date_add_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let date = date_add(vm, host, require_date(vm, this)?, arg(args, 0), false)?;
        new_date(vm, date)
    }
    fn date_subtract_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let date = date_add(vm, host, require_date(vm, this)?, arg(args, 0), true)?;
        new_date(vm, date)
    }
    fn time_shift(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], subtract: bool) -> R<Value> {
        let time = require_time(vm, this)?;
        let duration = negated_fields(to_temporal_duration(vm, host, arg(args, 0))?, subtract);
        let total = i128::from(cal::time_to_nanos(time)) + cal::total_time_nanos(&duration);
        new_time(vm, cal::nanos_to_time(total.rem_euclid(i128::from(cal::NS_PER_DAY)) as i64))
    }
    fn time_add_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        time_shift(vm, host, this, args, false)
    }
    fn time_subtract_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        time_shift(vm, host, this, args, true)
    }
    fn datetime_shift(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], subtract: bool) -> R<Value> {
        let (date, time) = require_datetime(vm, this)?;
        let duration = negated_fields(to_temporal_duration(vm, host, arg(args, 0))?, subtract);
        let (date, time) = datetime_add(date, time, duration)?;
        new_datetime(vm, date, time)
    }
    fn datetime_add_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        datetime_shift(vm, host, this, args, false)
    }
    fn datetime_subtract_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        datetime_shift(vm, host, this, args, true)
    }
    fn year_month_shift(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], subtract: bool) -> R<Value> {
        let (year, month) = require_year_month(vm, this)?;
        let added = date_add(vm, host, IsoDate { year, month, day: 1 }, arg(args, 0), subtract)?;
        new_year_month(vm, added.year, added.month)
    }
    fn year_month_add_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        year_month_shift(vm, host, this, args, false)
    }
    fn year_month_subtract_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        year_month_shift(vm, host, this, args, true)
    }
    fn month_day_shift(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], subtract: bool) -> R<Value> {
        let (month, day) = require_month_day(vm, this)?;
        let added = date_add(vm, host, IsoDate { year: 1972, month, day }, arg(args, 0), subtract)?;
        new_month_day(vm, added.month, added.day)
    }
    fn month_day_add_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        month_day_shift(vm, host, this, args, false)
    }
    fn month_day_subtract_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        month_day_shift(vm, host, this, args, true)
    }
    fn date_until_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = require_date(vm, this)?;
        let end = to_date(vm, host, arg(args, 0), Value::UNDEFINED)?;
        date_until(vm, host, start, end, arg(args, 1), false)
    }
    fn date_since_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = require_date(vm, this)?;
        let end = to_date(vm, host, arg(args, 0), Value::UNDEFINED)?;
        date_until(vm, host, start, end, arg(args, 1), true)
    }
    fn time_until_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], negate: bool) -> R<Value> {
        let start = require_time(vm, this)?;
        let end = to_time(vm, host, arg(args, 0))?;
        let opts = diff_options(vm, host, arg(args, 1), TemporalUnit::Hour, TemporalUnit::Nanosecond, TemporalUnit::Hour)?;
        let mut result = time_until(start, end, opts)?;
        if negate { result = cal::negate_duration(&result); }
        new_duration_rec(vm, result)
    }
    fn time_until_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        time_until_impl(vm, host, this, args, false)
    }
    fn time_since_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        time_until_impl(vm, host, this, args, true)
    }
    fn datetime_until_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], negate: bool) -> R<Value> {
        let start = require_datetime(vm, this)?;
        let end = to_datetime(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let mut result = datetime_until(vm, host, start, end, arg(args, 1))?;
        if negate { result = cal::negate_duration(&result); }
        new_duration_rec(vm, result)
    }
    fn datetime_until_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        datetime_until_impl(vm, host, this, args, false)
    }
    fn datetime_since_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        datetime_until_impl(vm, host, this, args, true)
    }
    fn year_month_until_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], negate: bool) -> R<Value> {
        let (y1, m1) = require_year_month(vm, this)?;
        let (y2, m2) = to_year_month(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let opts = diff_options(vm, host, arg(args, 1), TemporalUnit::Year, TemporalUnit::Month, TemporalUnit::Year)?;
        if !matches!(opts.largest, TemporalUnit::Year | TemporalUnit::Month)
            || !matches!(opts.smallest, TemporalUnit::Year | TemporalUnit::Month)
        {
            return Err(err(ErrorKind::RangeError, "invalid year-month unit"));
        }
        let mut total = i64::from(y2 - y1) * 12 + i64::from(m2 - m1);
        if negate { total = -total; }
        let mut fields = [0i64; 10];
        if opts.largest == TemporalUnit::Year { fields[0] = total / 12; fields[1] = total % 12; }
        else { fields[1] = total; }
        new_duration_rec(vm, DurationRec::from_array(fields))
    }
    fn year_month_until_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        year_month_until_impl(vm, host, this, args, false)
    }
    fn year_month_since_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        year_month_until_impl(vm, host, this, args, true)
    }
    fn month_day_until_impl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], negate: bool) -> R<Value> {
        let (month, day) = require_month_day(vm, this)?;
        let (other_month, other_day) = to_month_day(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let start = IsoDate { year: 1972, month, day };
        let end = IsoDate { year: 1972, month: other_month, day: other_day };
        date_until(vm, host, start, end, arg(args, 1), negate)
    }
    fn month_day_until_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        month_day_until_impl(vm, host, this, args, false)
    }
    fn month_day_since_m(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        month_day_until_impl(vm, host, this, args, true)
    }
    fn date_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = date_epoch(require_date(vm, this)?);
        let other = to_date(vm, host, arg(args, 0), Value::UNDEFINED)?;
        Ok(flag(start == date_epoch(other)))
    }
    fn time_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = cal::time_to_nanos(require_time(vm, this)?);
        let other = cal::time_to_nanos(to_time(vm, host, arg(args, 0))?);
        Ok(flag(start == other))
    }
    fn datetime_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = require_datetime(vm, this)?;
        let other = to_datetime(vm, host, arg(args, 0), Value::UNDEFINED)?;
        Ok(flag(epoch_nanos(start.0, start.1) == epoch_nanos(other.0, other.1)))
    }
    fn year_month_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = require_year_month(vm, this)?;
        let other = to_year_month(vm, host, arg(args, 0), Value::UNDEFINED)?;
        Ok(flag(start == other))
    }
    fn month_day_equals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
        let start = require_month_day(vm, this)?;
        let other = to_month_day(vm, host, arg(args, 0), Value::UNDEFINED)?;
        Ok(flag(start == other))
    }
    fn compare_date(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let left = to_date(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let right = to_date(vm, host, arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::from_i32(date_epoch(left).cmp(&date_epoch(right)) as i32))
    }
    fn compare_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let left = cal::time_to_nanos(to_time(vm, host, arg(args, 0))?);
        let right = cal::time_to_nanos(to_time(vm, host, arg(args, 1))?);
        Ok(Value::from_i32(left.cmp(&right) as i32))
    }
    fn compare_datetime(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let left = to_datetime(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let right = to_datetime(vm, host, arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::from_i32(epoch_nanos(left.0, left.1).cmp(&epoch_nanos(right.0, right.1)) as i32))
    }
    fn compare_year_month(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let left = to_year_month(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let right = to_year_month(vm, host, arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::from_i32((i64::from(left.0) * 12 + i64::from(left.1)).cmp(&(i64::from(right.0) * 12 + i64::from(right.1))) as i32))
    }
    fn compare_month_day(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
        let left = to_month_day(vm, host, arg(args, 0), Value::UNDEFINED)?;
        let right = to_month_day(vm, host, arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::from_i32((left.0 * 32 + left.1).cmp(&(right.0 * 32 + right.1)) as i32))
    }
    fn date_to_string(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
        Ok(sval(vm, &cal::format_iso_date(require_date(vm, this)?)))
    }
    fn time_to_string(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
        Ok(sval(vm, &cal::format_time_auto(require_time(vm, this)?)))
    }
    fn datetime_to_string(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
        let (date, time) = require_datetime(vm, this)?;
        Ok(sval(vm, &format!("{}T{}", cal::format_iso_date(date), cal::format_time_auto(time))))
    }
    fn year_month_to_string(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
        let (year, month) = require_year_month(vm, this)?;
        Ok(sval(vm, &cal::format_iso_year_month(year, month)))
    }
    fn month_day_to_string(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
        let (month, day) = require_month_day(vm, this)?;
        Ok(sval(vm, &cal::format_iso_month_day(month, day)))
    }
    fn install_type(vm: &mut Vm, temporal: ObjectId, spec: (&str, NativeFnPtr, u32),
        statics: &[(&str, NativeFnPtr, u32)], methods: &[(&str, NativeFnPtr, u32)], getters: &[(&str, NativeFnPtr)])
    {
        let Ok((proto, ctor_id)) = add_constructor(vm, temporal, spec.0, spec.1, spec.2) else { return; };
        for &(method_name, func, len) in statics { add_method_len(vm, ctor_id, method_name, func, len); }
        for &(method_name, func, len) in methods { add_method_len(vm, proto, method_name, func, len); }
        for &(getter_name, func) in getters { add_getter(vm, proto, getter_name, func); }
    }
    pub(crate) fn install_plain_temporal(vm: &mut Vm, temporal: ObjectId) {
        let base = vm.enter_roots();
        install_type(vm, temporal, ("PlainDate", date_ctor, 3),
            &[("from", date_from, 1), ("compare", compare_date, 2)],
            &[("with", date_with, 1), ("add", date_add_m, 1), ("subtract", date_subtract_m, 1),
              ("until", date_until_m, 1), ("since", date_since_m, 1), ("equals", date_equals, 1),
              ("toString", date_to_string, 0), ("toJSON", date_to_string, 0), ("valueOf", value_of, 0)],
            &[("year", date_year), ("month", date_month), ("day", date_day), ("monthCode", date_month_code),
              ("dayOfWeek", date_day_of_week), ("dayOfYear", date_day_of_year), ("weekOfYear", date_week_of_year),
              ("daysInMonth", date_days_in_month), ("daysInYear", date_days_in_year),
              ("inLeapYear", date_in_leap_year), ("calendarId", date_calendar_id)]);
        install_type(vm, temporal, ("PlainTime", time_ctor, 0),
            &[("from", time_from, 1), ("compare", compare_time, 2)],
            &[("with", time_with, 1), ("add", time_add_m, 1), ("subtract", time_subtract_m, 1),
              ("until", time_until_m, 1), ("since", time_since_m, 1), ("equals", time_equals, 1),
              ("toString", time_to_string, 0), ("toJSON", time_to_string, 0), ("valueOf", value_of, 0)],
            &[("hour", time_hour), ("minute", time_minute), ("second", time_second),
              ("millisecond", time_millisecond), ("microsecond", time_microsecond), ("nanosecond", time_nanosecond)]);
        install_type(vm, temporal, ("PlainDateTime", datetime_ctor, 3),
            &[("from", datetime_from, 1), ("compare", compare_datetime, 2)],
            &[("with", datetime_with, 1), ("add", datetime_add_m, 1), ("subtract", datetime_subtract_m, 1),
              ("until", datetime_until_m, 1), ("since", datetime_since_m, 1), ("equals", datetime_equals, 1),
              ("toString", datetime_to_string, 0), ("toJSON", datetime_to_string, 0), ("valueOf", value_of, 0)],
            &[("year", datetime_year), ("month", datetime_month), ("day", datetime_day),
              ("monthCode", datetime_month_code), ("dayOfWeek", datetime_day_of_week),
              ("dayOfYear", datetime_day_of_year), ("weekOfYear", datetime_week_of_year),
              ("daysInMonth", datetime_days_in_month), ("daysInYear", datetime_days_in_year),
              ("inLeapYear", datetime_in_leap_year), ("hour", datetime_hour), ("minute", datetime_minute),
              ("second", datetime_second), ("millisecond", datetime_millisecond),
              ("microsecond", datetime_microsecond), ("nanosecond", datetime_nanosecond), ("calendarId", datetime_calendar_id)]);
        install_type(vm, temporal, ("PlainYearMonth", year_month_ctor, 2),
            &[("from", year_month_from, 1), ("compare", compare_year_month, 2)],
            &[("with", year_month_with, 1), ("add", year_month_add_m, 1), ("subtract", year_month_subtract_m, 1),
              ("until", year_month_until_m, 1), ("since", year_month_since_m, 1),
              ("equals", year_month_equals, 1), ("toString", year_month_to_string, 0),
              ("toJSON", year_month_to_string, 0), ("valueOf", value_of, 0)],
            &[("year", ym_year), ("month", ym_month), ("monthCode", ym_month_code),
              ("daysInMonth", ym_days_in_month), ("daysInYear", ym_days_in_year),
              ("inLeapYear", ym_in_leap_year), ("calendarId", year_month_calendar_id)]);
        install_type(vm, temporal, ("PlainMonthDay", month_day_ctor, 2),
            &[("from", month_day_from, 1), ("compare", compare_month_day, 2)],
            &[("with", month_day_with, 1), ("add", month_day_add_m, 1), ("subtract", month_day_subtract_m, 1),
              ("until", month_day_until_m, 1), ("since", month_day_since_m, 1),
              ("equals", month_day_equals, 1), ("toString", month_day_to_string, 0),
              ("toJSON", month_day_to_string, 0), ("valueOf", value_of, 0)],
            &[("month", md_month), ("day", md_day), ("monthCode", md_month_code), ("calendarId", month_day_calendar_id)]);
        vm.exit_roots(base);
    }
}
pub(crate) use imp::install_plain_temporal;
pub(crate) use imp::relative_date_time;
