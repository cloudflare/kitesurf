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

    #[optimize(size)]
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

thread_local! {
    static LAST_PARTS: Cell<DateParts> = const { Cell::new(DateParts::EPOCH) };
}

/// Returns the cached calendar breakdown for `local_ms`, recomputing only on a miss.
/// Callers pass finite clipped timestamps so integer division stays exact.
#[inline]
#[optimize(size)]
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
