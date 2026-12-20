// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ISO-8601 proleptic Gregorian calendar math, durations, parsers and formatting.

#[rustfmt::skip]
mod imp {
    pub const MIN_YEAR: i32 = -271_821;
    pub const MAX_YEAR: i32 = 275_760;
    pub const MIN_EPOCH_DAY: i64 = -100_000_001;
    pub const MAX_EPOCH_DAY: i64 = 100_000_000;
    pub const NS_PER_SECOND: i64 = 1_000_000_000;
    pub const NS_PER_MINUTE: i64 = 60 * NS_PER_SECOND;
    pub const NS_PER_HOUR: i64 = 60 * NS_PER_MINUTE;
    pub const NS_PER_DAY: i64 = 24 * NS_PER_HOUR;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct IsoDate { pub year: i32, pub month: i32, pub day: i32 }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct IsoTime {
        pub hour: i32, pub minute: i32, pub second: i32,
        pub millisecond: i32, pub microsecond: i32, pub nanosecond: i32,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct DurationRec {
        pub years: i64, pub months: i64, pub weeks: i64, pub days: i64,
        pub hours: i64, pub minutes: i64, pub seconds: i64,
        pub milliseconds: i64, pub microseconds: i64, pub nanoseconds: i64,
    }

    impl DurationRec {
        pub fn to_array(self) -> [i64; 10] {
            [self.years, self.months, self.weeks, self.days, self.hours,
             self.minutes, self.seconds, self.milliseconds, self.microseconds, self.nanoseconds]
        }
        pub fn from_array(f: [i64; 10]) -> Self {
            Self { years: f[0], months: f[1], weeks: f[2], days: f[3], hours: f[4],
                minutes: f[5], seconds: f[6], milliseconds: f[7], microseconds: f[8], nanoseconds: f[9] }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RoundingMode { Ceil, Floor, Expand, Trunc, HalfCeil, HalfFloor, HalfExpand, HalfTrunc, HalfEven }

    impl RoundingMode {
        pub fn parse(text: &str) -> Option<Self> {
            Some(match text {
                "ceil" => Self::Ceil, "floor" => Self::Floor, "expand" => Self::Expand,
                "trunc" => Self::Trunc, "halfCeil" => Self::HalfCeil, "halfFloor" => Self::HalfFloor,
                "halfExpand" => Self::HalfExpand, "halfTrunc" => Self::HalfTrunc,
                "halfEven" => Self::HalfEven, _ => return None,
            })
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TemporalUnit { Year, Month, Week, Day, Hour, Minute, Second, Millisecond, Microsecond, Nanosecond }

    impl TemporalUnit {
        pub fn parse(text: &str) -> Option<Self> {
            Some(match text {
                "year" | "years" => Self::Year, "month" | "months" => Self::Month,
                "week" | "weeks" => Self::Week, "day" | "days" => Self::Day,
                "hour" | "hours" => Self::Hour, "minute" | "minutes" => Self::Minute,
                "second" | "seconds" => Self::Second, "millisecond" | "milliseconds" => Self::Millisecond,
                "microsecond" | "microseconds" => Self::Microsecond,
                "nanosecond" | "nanoseconds" => Self::Nanosecond, _ => return None,
            })
        }
        pub fn name(self) -> &'static str {
            match self {
                Self::Year => "year", Self::Month => "month", Self::Week => "week", Self::Day => "day",
                Self::Hour => "hour", Self::Minute => "minute", Self::Second => "second",
                Self::Millisecond => "millisecond", Self::Microsecond => "microsecond",
                Self::Nanosecond => "nanosecond",
            }
        }
        pub const fn rank(self) -> u8 { self as u8 }
        pub fn larger(self, other: Self) -> Self { if self.rank() <= other.rank() { self } else { other } }
        pub const fn is_time(self) -> bool { self.rank() >= Self::Hour.rank() }
        pub const fn nanos_per(self) -> Option<i128> {
            Some(match self {
                Self::Hour => NS_PER_HOUR as i128, Self::Minute => NS_PER_MINUTE as i128,
                Self::Second => NS_PER_SECOND as i128, Self::Millisecond => 1_000_000,
                Self::Microsecond => 1_000, Self::Nanosecond => 1, _ => return None,
            })
        }
    }

    pub fn is_leap_year(year: i32) -> bool { is_leap_year_i64(i64::from(year)) }
    fn is_leap_year_i64(year: i64) -> bool { year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) }
    pub fn days_in_year(year: i32) -> i32 { if is_leap_year(year) { 366 } else { 365 } }
    pub fn days_in_month(year: i32, month: i32) -> i32 { days_in_month_i64(i64::from(year), i64::from(month)) as i32 }
    fn days_in_month_i64(year: i64, month: i64) -> i64 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if is_leap_year_i64(year) => 29,
            2 => 28,
            _ => 0,
        }
    }

    fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
        let adjusted = year - i64::from(month <= 2);
        let era = adjusted.div_euclid(400);
        let yoe = adjusted - era * 400;
        let shifted_month = month + if month > 2 { -3 } else { 9 };
        let doy = (153 * shifted_month + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    pub fn iso_to_epoch_days(year: i32, month: i32, day: i32) -> i64 {
        days_from_civil(i64::from(year), i64::from(month), i64::from(day))
    }

    pub fn epoch_days_to_iso(days: i64) -> IsoDate {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let mut year = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        if month <= 2 { year += 1; }
        IsoDate { year: year as i32, month: month as i32, day: day as i32 }
    }

    pub fn iso_day_of_week(epoch_day: i64) -> i32 { ((epoch_day + 3).rem_euclid(7) + 1) as i32 }

    pub fn iso_day_of_year(date: IsoDate) -> i32 {
        (iso_to_epoch_days(date.year, date.month, date.day) - iso_to_epoch_days(date.year, 1, 1) + 1) as i32
    }

    pub fn iso_week_of_year(date: IsoDate) -> i32 {
        let days = iso_to_epoch_days(date.year, date.month, date.day);
        let weekday = i64::from(iso_day_of_week(days));
        let thursday_year = epoch_days_to_iso(days + (4 - weekday)).year;
        let jan4 = iso_to_epoch_days(thursday_year, 1, 4);
        let week1_monday = jan4 - (i64::from(iso_day_of_week(jan4)) - 1);
        ((days - week1_monday) / 7 + 1) as i32
    }

    pub fn date_within_limits(date: IsoDate) -> bool {
        (MIN_EPOCH_DAY..=MAX_EPOCH_DAY).contains(&iso_to_epoch_days(date.year, date.month, date.day))
    }

    pub fn validate_iso_date(year: i32, month: i32, day: i32) -> Option<IsoDate> {
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) { return None; }
        let date = IsoDate { year, month, day };
        date_within_limits(date).then_some(date)
    }

    pub fn regulate_iso_date(year: i64, month: i64, day: i64, constrain: bool) -> Option<IsoDate> {
        if year < i64::from(MIN_YEAR) || year > i64::from(MAX_YEAR) { return None; }
        if !constrain { return validate_iso_date(year as i32, month as i32, day as i32); }
        let year = year as i32;
        let month = month.clamp(1, 12) as i32;
        let day = day.clamp(1, i64::from(days_in_month(year, month))) as i32;
        let date = IsoDate { year, month, day };
        date_within_limits(date).then_some(date)
    }

    pub fn balance_iso_date(year: i64, month: i64, day: i64) -> Option<IsoDate> {
        let total_months = year.checked_mul(12)?.checked_add(month - 1)?;
        let balanced_year = total_months.div_euclid(12);
        let balanced_month = total_months.rem_euclid(12) + 1;
        let epoch = days_from_civil(balanced_year, balanced_month, 1).checked_add(day - 1)?;
        (MIN_EPOCH_DAY..=MAX_EPOCH_DAY).contains(&epoch).then(|| epoch_days_to_iso(epoch))
    }

    pub fn add_iso_date(date: IsoDate, years: i64, months: i64, weeks: i64, days: i64) -> Option<IsoDate> {
        let total_months = i64::from(date.year).checked_mul(12)?
            .checked_add(i64::from(date.month - 1))?.checked_add(years.checked_mul(12)?)?
            .checked_add(months)?;
        let balanced_year = total_months.div_euclid(12);
        let balanced_month = total_months.rem_euclid(12) + 1;
        let balanced_day = i64::from(date.day).min(days_in_month_i64(balanced_year, balanced_month));
        let epoch = days_from_civil(balanced_year, balanced_month, balanced_day)
            .checked_add(weeks.checked_mul(7)?)?.checked_add(days)?;
        (MIN_EPOCH_DAY..=MAX_EPOCH_DAY).contains(&epoch).then(|| epoch_days_to_iso(epoch))
    }

    pub fn validate_iso_time(time: IsoTime) -> Option<IsoTime> {
        let valid = (0..=23).contains(&time.hour) && (0..=59).contains(&time.minute)
            && (0..=59).contains(&time.second) && (0..=999).contains(&time.millisecond)
            && (0..=999).contains(&time.microsecond) && (0..=999).contains(&time.nanosecond);
        valid.then_some(time)
    }

    pub fn time_to_nanos(t: IsoTime) -> i64 {
        i64::from(t.hour) * NS_PER_HOUR + i64::from(t.minute) * NS_PER_MINUTE
            + i64::from(t.second) * NS_PER_SECOND + i64::from(t.millisecond) * 1_000_000
            + i64::from(t.microsecond) * 1_000 + i64::from(t.nanosecond)
    }

    pub fn nanos_to_time(nanos: i64) -> IsoTime {
        let ns = nanos.rem_euclid(NS_PER_DAY);
        let hour = ns / NS_PER_HOUR;
        let rem = ns % NS_PER_HOUR;
        let minute = rem / NS_PER_MINUTE;
        let rem = rem % NS_PER_MINUTE;
        let second = rem / NS_PER_SECOND;
        let rem = rem % NS_PER_SECOND;
        IsoTime {
            hour: hour as i32, minute: minute as i32, second: second as i32,
            millisecond: (rem / 1_000_000) as i32, microsecond: ((rem / 1_000) % 1_000) as i32,
            nanosecond: (rem % 1_000) as i32,
        }
    }

    pub fn balance_iso_time(hour: i64, minute: i64, second: i64, millisecond: i64, microsecond: i64, nanosecond: i64) -> (i64, IsoTime) {
        let total = hour * NS_PER_HOUR + minute * NS_PER_MINUTE + second * NS_PER_SECOND
            + millisecond * 1_000_000 + microsecond * 1_000 + nanosecond;
        (total.div_euclid(NS_PER_DAY), nanos_to_time(total))
    }

    pub fn duration_sign(duration: &DurationRec) -> i32 {
        let fields = duration.to_array();
        if fields.iter().any(|&value| value < 0) { return -1; }
        if fields.iter().any(|&value| value > 0) { return 1; }
        0
    }

    pub fn is_valid_duration(duration: &DurationRec) -> bool {
        let fields = duration.to_array();
        let mut sign = 0i32;
        for value in fields {
            let current = value.signum() as i32;
            if current != 0 {
                if sign != 0 && current != sign { return false; }
                sign = current;
            }
        }
        let date_limit = 1i128 << 32;
        if fields[..4].iter().any(|value| i128::from(*value).abs() >= date_limit) { return false; }
        total_time_nanos(duration).abs() < (1i128 << 53) * 1_000_000_000
    }

    pub fn negate_duration(duration: &DurationRec) -> DurationRec {
        let mut fields = duration.to_array();
        for value in &mut fields { *value = -*value; }
        DurationRec::from_array(fields)
    }

    pub fn total_time_nanos(duration: &DurationRec) -> i128 {
        i128::from(duration.hours) * i128::from(NS_PER_HOUR)
            + i128::from(duration.minutes) * i128::from(NS_PER_MINUTE)
            + i128::from(duration.seconds) * i128::from(NS_PER_SECOND)
            + i128::from(duration.milliseconds) * 1_000_000
            + i128::from(duration.microseconds) * 1_000 + i128::from(duration.nanoseconds)
    }

    pub fn default_largest_unit(duration: &DurationRec) -> TemporalUnit {
        let fields = duration.to_array();
        let units = [TemporalUnit::Year, TemporalUnit::Month, TemporalUnit::Week, TemporalUnit::Day,
            TemporalUnit::Hour, TemporalUnit::Minute, TemporalUnit::Second,
            TemporalUnit::Millisecond, TemporalUnit::Microsecond, TemporalUnit::Nanosecond];
        for (unit, value) in units.into_iter().zip(fields) {
            if value != 0 { return unit; }
        }
        TemporalUnit::Nanosecond
    }

    pub fn round_to_increment(value: i128, increment: i128, mode: RoundingMode) -> i128 {
        if increment <= 0 { return value; }
        let quotient = value / increment;
        let remainder = value % increment;
        if remainder == 0 { return value; }
        let sign = value.signum();
        let away = quotient + sign;
        let doubled = remainder.abs() * 2;
        let rounded = match mode {
            RoundingMode::Trunc => quotient,
            RoundingMode::Expand => away,
            RoundingMode::Ceil => if remainder > 0 { away } else { quotient },
            RoundingMode::Floor => if remainder < 0 { away } else { quotient },
            half => {
                if doubled > increment { away }
                else if doubled < increment { quotient }
                else {
                    match half {
                        RoundingMode::HalfExpand => away,
                        RoundingMode::HalfTrunc => quotient,
                        RoundingMode::HalfCeil => if sign > 0 { away } else { quotient },
                        RoundingMode::HalfFloor => if sign < 0 { away } else { quotient },
                        RoundingMode::HalfEven => if quotient % 2 == 0 { quotient } else { away },
                        _ => quotient,
                    }
                }
            }
        };
        rounded * increment
    }

    fn strip_calendar_annotation(text: &str) -> Option<&str> {
        let Some(index) = text.find('[') else { return Some(text); };
        let suffix = &text[index..];
        let ok = suffix.eq_ignore_ascii_case("[u-ca=iso8601]") || suffix.eq_ignore_ascii_case("[!u-ca=iso8601]");
        ok.then_some(&text[..index])
    }

    fn parse_year(text: &str) -> Option<(i32, &str)> {
        let bytes = text.as_bytes();
        if bytes.is_empty() { return None; }
        if bytes[0] == b'+' || bytes[0] == b'-' {
            if bytes.len() < 7 || !bytes[1..7].iter().all(u8::is_ascii_digit) { return None; }
            let mut value = 0i32;
            for &digit in &bytes[1..7] { value = value * 10 + i32::from(digit - b'0'); }
            if bytes[0] == b'-' { if value == 0 { return None; } value = -value; }
            return Some((value, &text[7..]));
        }
        if bytes.len() < 4 || !bytes[..4].iter().all(u8::is_ascii_digit) { return None; }
        let mut value = 0i32;
        for &digit in &bytes[..4] { value = value * 10 + i32::from(digit - b'0'); }
        Some((value, &text[4..]))
    }

    fn parse_two_digits(text: &str) -> Option<(i32, &str)> {
        let bytes = text.as_bytes();
        if bytes.len() < 2 || !bytes[..2].iter().all(u8::is_ascii_digit) { return None; }
        Some((i32::from(bytes[0] - b'0') * 10 + i32::from(bytes[1] - b'0'), &text[2..]))
    }

    pub fn parse_iso_date(text: &str) -> Option<IsoDate> {
        let text = strip_calendar_annotation(text)?;
        let (year, rest) = parse_year(text)?;
        let rest = rest.strip_prefix('-')?;
        let (month, rest) = parse_two_digits(rest)?;
        let rest = rest.strip_prefix('-')?;
        let (day, rest) = parse_two_digits(rest)?;
        if !rest.is_empty() { return None; }
        validate_iso_date(year, month, day)
    }

    fn split_zone_suffix(text: &str) -> (&str, &str) {
        match text.as_bytes().iter().position(|&b| matches!(b, b'Z' | b'z' | b'+' | b'-')) {
            Some(position) => (&text[..position], &text[position..]),
            None => (text, ""),
        }
    }

    fn valid_zone_suffix(suffix: &str) -> bool {
        if suffix.is_empty() || suffix.eq_ignore_ascii_case("Z") { return suffix.is_empty() || suffix.len() == 1; }
        let bytes = suffix.as_bytes();
        if !matches!(bytes.first(), Some(b'+') | Some(b'-')) { return false; }
        let rest = &suffix[1..];
        let Some((hour, rest)) = parse_two_digits(rest) else { return false; };
        if hour > 23 { return false; }
        if rest.is_empty() { return true; }
        let Some(rest) = rest.strip_prefix(':') else { return false; };
        let Some((minute, rest)) = parse_two_digits(rest) else { return false; };
        if minute > 59 { return false; }
        if rest.is_empty() { return true; }
        let Some(rest) = rest.strip_prefix(':') else { return false; };
        let Some((second, rest)) = parse_two_digits(rest) else { return false; };
        second <= 59 && rest.is_empty()
    }

    fn parse_time_core(text: &str) -> Option<IsoTime> {
        let (hour, rest) = parse_two_digits(text)?;
        if hour > 23 { return None; }
        let (minute, rest) = match rest.strip_prefix(':') {
            Some(after) => parse_two_digits(after)?,
            None => (0, rest),
        };
        if minute > 59 { return None; }
        let (second, rest) = match rest.strip_prefix(':') {
            Some(after) => parse_two_digits(after)?,
            None => (0, rest),
        };
        if second > 59 { return None; }
        let mut millisecond = 0;
        let mut microsecond = 0;
        let mut nanosecond = 0;
        if let Some(after) = rest.strip_prefix('.') {
            let digits: Vec<u8> = after.bytes().collect();
            if digits.is_empty() || digits.len() > 9 || !digits.iter().all(u8::is_ascii_digit) { return None; }
            let mut padded = [b'0'; 9];
            padded[..digits.len()].copy_from_slice(&digits);
            let ns = |start: usize| -> i32 {
                (i32::from(padded[start] - b'0') * 100) + (i32::from(padded[start + 1] - b'0') * 10)
                    + i32::from(padded[start + 2] - b'0')
            };
            millisecond = ns(0); microsecond = ns(3); nanosecond = ns(6);
        } else if !rest.is_empty() {
            return None;
        }
        Some(IsoTime { hour, minute, second, millisecond, microsecond, nanosecond })
    }

    pub fn parse_iso_time(text: &str) -> Option<IsoTime> {
        let text = strip_calendar_annotation(text)?;
        let text = text.strip_prefix('T').or_else(|| text.strip_prefix('t')).unwrap_or(text);
        let (core, zone) = split_zone_suffix(text);
        if !valid_zone_suffix(zone) { return None; }
        parse_time_core(core)
    }

    pub fn parse_iso_datetime(text: &str) -> Option<(IsoDate, IsoTime)> {
        let text = strip_calendar_annotation(text)?;
        let Some(separator) = text.find(['T', 't']) else {
            return parse_iso_date(text).map(|date| (date, IsoTime::default()));
        };
        let date = parse_iso_date(&text[..separator])?;
        let (core, zone) = split_zone_suffix(&text[separator + 1..]);
        if !valid_zone_suffix(zone) { return None; }
        Some((date, parse_time_core(core)?))
    }

    fn parse_i64_digits(text: &str) -> Option<i64> {
        if text.is_empty() { return None; }
        let mut value = 0i64;
        for byte in text.bytes() {
            if !byte.is_ascii_digit() { return None; }
            value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
        }
        Some(value)
    }

    fn apply_duration_fraction(duration: &mut DurationRec, unit: u8, digits: u64, length: u32) -> Option<()> {
        let scale = 10u64.checked_pow(length)?;
        let unit_nanos: i128 = match unit {
            b'H' => i128::from(NS_PER_HOUR), b'M' => i128::from(NS_PER_MINUTE),
            b'S' => i128::from(NS_PER_SECOND), _ => return None,
        };
        let mut nanos = (i128::from(digits) * unit_nanos) / i128::from(scale);
        if unit == b'H' {
            duration.minutes = duration.minutes.checked_add((nanos / i128::from(NS_PER_MINUTE)) as i64)?;
            nanos %= i128::from(NS_PER_MINUTE);
        }
        if unit == b'H' || unit == b'M' {
            duration.seconds = duration.seconds.checked_add((nanos / i128::from(NS_PER_SECOND)) as i64)?;
            nanos %= i128::from(NS_PER_SECOND);
        }
        duration.milliseconds = duration.milliseconds.checked_add((nanos / 1_000_000) as i64)?;
        let rem = nanos % 1_000_000;
        duration.microseconds = duration.microseconds.checked_add((rem / 1_000) as i64)?;
        duration.nanoseconds = duration.nanoseconds.checked_add((rem % 1_000) as i64)?;
        Some(())
    }

    pub fn parse_iso_duration(text: &str) -> Option<DurationRec> {
        let bytes = text.as_bytes();
        let mut index = 0usize;
        let mut sign = 1i64;
        if matches!(bytes.first(), Some(&b'+') | Some(&b'-')) {
            if bytes[0] == b'-' { sign = -1; }
            index = 1;
        }
        if bytes.get(index) != Some(&b'P') { return None; }
        index += 1;
        let mut duration = DurationRec::default();
        let mut in_time = false;
        let mut stage = 0u8;
        let mut any_component = false;
        while index < bytes.len() {
            if bytes[index] == b'T' {
                if in_time { return None; }
                in_time = true; stage = 0; index += 1;
                if index == bytes.len() { return None; }
                continue;
            }
            let start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() { index += 1; }
            if index == start { return None; }
            let integer = parse_i64_digits(&text[start..index])?;
            let mut fraction: Option<(u64, u32)> = None;
            if in_time && bytes.get(index) == Some(&b'.') {
                index += 1;
                let fraction_start = index;
                while index < bytes.len() && bytes[index].is_ascii_digit() { index += 1; }
                let length = index - fraction_start;
                if length == 0 || length > 9 { return None; }
                fraction = Some((parse_i64_digits(&text[fraction_start..index])? as u64, length as u32));
            }
            let unit = *bytes.get(index)?;
            index += 1;
            any_component = true;
            if in_time {
                let ok = match (stage, unit) {
                    (0, b'H') => { stage = 1; duration.hours = integer; true }
                    (0 | 1, b'M') => { stage = 2; duration.minutes = integer; true }
                    (0..=2, b'S') => { stage = 3; duration.seconds = integer; true }
                    _ => false,
                };
                if !ok { return None; }
                if let Some((digits, length)) = fraction {
                    if index != bytes.len() { return None; }
                    apply_duration_fraction(&mut duration, unit, digits, length)?;
                }
            } else {
                if fraction.is_some() { return None; }
                match (stage, unit) {
                    (0, b'Y') => { stage = 1; duration.years = integer; }
                    (0 | 1, b'M') => { stage = 2; duration.months = integer; }
                    (0..=2, b'W') => { stage = 3; duration.weeks = integer; }
                    (0..=3, b'D') => { stage = 4; duration.days = integer; }
                    _ => return None,
                }
            }
        }
        if !any_component { return None; }
        let fields = duration.to_array();
        let mut negated = [0i64; 10];
        for (slot, value) in negated.iter_mut().zip(fields) { *slot = value.checked_mul(sign)?; }
        let duration = DurationRec::from_array(negated);
        is_valid_duration(&duration).then_some(duration)
    }

    pub fn format_year(year: i32) -> String {
        if (0..=9999).contains(&year) { format!("{year:04}") }
        else if year < 0 { format!("-{:06}", year.unsigned_abs()) }
        else { format!("+{year:06}") }
    }

    pub fn format_iso_date(date: IsoDate) -> String {
        format!("{}-{:02}-{:02}", format_year(date.year), date.month, date.day)
    }
    pub fn format_iso_year_month(year: i32, month: i32) -> String { format!("{}-{month:02}", format_year(year)) }
    pub fn format_iso_month_day(month: i32, day: i32) -> String { format!("{month:02}-{day:02}") }

    pub fn format_time_digits(time: IsoTime, digits: u8) -> String {
        let mut out = format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second);
        if digits > 0 {
            let fraction = format!("{:03}{:03}{:03}", time.millisecond, time.microsecond, time.nanosecond);
            out.push('.');
            out.push_str(&fraction[..usize::from(digits.min(9))]);
        }
        out
    }

    pub fn format_time_auto(time: IsoTime) -> String {
        let digits = if time.nanosecond != 0 { 9 } else if time.microsecond != 0 { 6 }
            else if time.millisecond != 0 { 3 } else { 0 };
        format_time_digits(time, digits)
    }

    fn append_seconds(out: &mut String, seconds: i64, millisecond: i64, microsecond: i64, nanosecond: i64) {
        out.push_str(&seconds.unsigned_abs().to_string());
        if millisecond == 0 && microsecond == 0 && nanosecond == 0 { return; }
        let digits = format!("{:03}{:03}{:03}", millisecond.unsigned_abs(), microsecond.unsigned_abs(), nanosecond.unsigned_abs());
        out.push('.');
        out.push_str(digits.trim_end_matches('0'));
    }

    pub fn format_duration(duration: &DurationRec) -> String {
        let sign = duration_sign(duration);
        let mut out = String::new();
        if sign < 0 { out.push('-'); }
        out.push('P');
        let mut date_part = String::new();
        for (value, suffix) in [(duration.years, 'Y'), (duration.months, 'M'), (duration.weeks, 'W'), (duration.days, 'D')] {
            if value != 0 { date_part.push_str(&value.unsigned_abs().to_string()); date_part.push(suffix); }
        }
        let mut time_part = String::new();
        if duration.hours != 0 { time_part.push_str(&duration.hours.unsigned_abs().to_string()); time_part.push('H'); }
        if duration.minutes != 0 { time_part.push_str(&duration.minutes.unsigned_abs().to_string()); time_part.push('M'); }
        if duration.seconds != 0 || duration.milliseconds != 0 || duration.microseconds != 0 || duration.nanoseconds != 0 {
            append_seconds(&mut time_part, duration.seconds, duration.milliseconds, duration.microseconds, duration.nanoseconds);
            time_part.push('S');
        }
        out.push_str(&date_part);
        if !time_part.is_empty() { out.push('T'); out.push_str(&time_part); }
        else if date_part.is_empty() { out.push_str("T0S"); }
        out
    }

    pub fn parse_month_code(text: &str) -> Option<i32> {
        let bytes = text.as_bytes();
        if bytes.len() != 3 || bytes[0] != b'M' || !bytes[1..].iter().all(u8::is_ascii_digit) { return None; }
        let month = i32::from(bytes[1] - b'0') * 10 + i32::from(bytes[2] - b'0');
        (1..=12).contains(&month).then_some(month)
    }
    pub fn format_month_code(month: i32) -> String { format!("M{month:02}") }
}
pub use imp::*;
