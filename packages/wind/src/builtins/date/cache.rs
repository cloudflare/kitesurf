// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Last broken-down calendar fields keyed by integer local milliseconds.
//! Formatting code calls several Date getters on the same timestamp before advancing it.

use core::cell::Cell;

/// Calendar and clock fields for one local millisecond timestamp.
/// Pure function of `local_ms`, so one thread-local entry is sound across realms and zones.
#[derive(Clone, Copy)]
pub(crate) struct DateParts {
    local_ms: i64,
    pub(crate) year: i32,
    pub(crate) month: u8,
    pub(crate) date: u8,
    pub(crate) week_day: u8,
    pub(crate) hours: u8,
    pub(crate) minutes: u8,
    pub(crate) seconds: u8,
    pub(crate) millis: u16,
}

impl DateParts {
    const EPOCH: Self = Self {
        local_ms: 0,
        year: 1970,
        month: 0,
        date: 1,
        week_day: 4,
        hours: 0,
        minutes: 0,
        seconds: 0,
        millis: 0,
    };

    fn from_local_ms(local_ms: i64) -> Self {
        let days = local_ms.div_euclid(86_400_000);
        let rem = local_ms.rem_euclid(86_400_000) as u32;
        let week_day = (days + 4).rem_euclid(7) as u8;
        let sec_total = rem / 1_000;
        let millis = (rem % 1_000) as u16;
        let seconds = (sec_total % 60) as u8;
        let min_total = sec_total / 60;
        let minutes = (min_total % 60) as u8;
        let hours = (min_total / 60) as u8;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u32;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = i64::from(yoe) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let date = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = (if m <= 2 { y + 1 } else { y }) as i32;
        Self {
            local_ms,
            year,
            month: (m - 1) as u8,
            date,
            week_day,
            hours,
            minutes,
            seconds,
            millis,
        }
    }
}

crate::platform::wind_local! {
    static LAST_PARTS: Cell<DateParts> = const { Cell::new(DateParts::EPOCH) };
}

/// Returns the cached calendar breakdown for `local_ms`, recomputing only on a miss.
/// Callers pass finite clipped timestamps so integer division stays exact.
#[inline]
pub(crate) fn parts(local_ms: i64) -> DateParts {
    LAST_PARTS.with(|cell| {
        let cached = cell.get();
        if cached.local_ms == local_ms {
            return cached;
        }
        let fresh = DateParts::from_local_ms(local_ms);
        cell.set(fresh);
        fresh
    })
}

#[cfg(test)]
mod tests {
    use super::{DateParts, parts};
    use crate::counters::{Event, total};
    use crate::{Engine, ErrorKind, eval_fresh};

    fn fields(parts: DateParts) -> (i32, u8, u8, u8, u8, u8, u8, u16) {
        (
            parts.year,
            parts.month,
            parts.date,
            parts.week_day,
            parts.hours,
            parts.minutes,
            parts.seconds,
            parts.millis,
        )
    }

    #[test]
    fn date_parts_cache_matches_known_dates() {
        assert_eq!(fields(parts(0)), (1970, 0, 1, 4, 0, 0, 0, 0));
        assert_eq!(fields(parts(-1)), (1969, 11, 31, 3, 23, 59, 59, 999));
        let leap = (2024, 1, 29, 4, 13, 45, 30, 123);
        assert_eq!(fields(parts(1_709_214_330_123)), leap);
        assert_eq!(fields(parts(1_709_214_330_123)), leap);
    }

    #[test]
    fn date_shortcuts_avoid_builtin_calls_and_handle_edge_cases() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var d = new Date(1709214330123);
                 function spin(n) {
                     var s = 0;
                     for (var i = 0; i < n; i++) {
                         d.setTime(1709214330123 + i * 1000);
                         s += d.getFullYear() + d.getMonth() + d.getDate() + d.getDay()
                             + d.getHours() + d.getMinutes() + d.getSeconds()
                             + d.getMilliseconds();
                     }
                     return s;
                 }
                 spin(2);",
            )
            .expect("setup");
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script("spin(8)").expect("spin"), "18180");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        } else {
            assert_eq!(engine.eval_script("spin(8)").expect("spin"), "18180");
        }
        assert_eq!(
            eval_fresh(
                "var inv = new Date(NaN);
                 [inv.getFullYear(), inv.getMonth(), inv.getDate(), inv.getDay(),
                  inv.getHours(), inv.getMinutes(), inv.getSeconds(),
                  inv.getMilliseconds()].every(Number.isNaN)"
            )
            .expect("invalid date"),
            "true"
        );
        assert_eq!(
            eval_fresh(
                "var d = new Date(0);
                 [Object.is(d.setTime(-0), 0), Number.isNaN(d.setTime()),
                  d.setTime(\"1000\"), d.setTime({ valueOf() { return 2000; } }),
                  Date.prototype.getUTCFullYear.call(d),
                  Date.prototype.getFullYear.call(d)].join(\",\")"
            )
            .expect("setTime"),
            "true,true,1000,2000,1970,1970"
        );
        for source in [
            "Date.prototype.getDay.call({})",
            "Date.prototype.setTime.call({}, 0)",
        ] {
            let error = eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
        }
    }
}
