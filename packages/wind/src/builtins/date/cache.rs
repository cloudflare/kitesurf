// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Last broken-down calendar fields keyed by integer local milliseconds.
//! Formatting code calls several Date getters on the same timestamp before advancing it.

use core::cell::Cell;

use crate::value::Value;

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

    #[inline(always)]
    pub(crate) fn to_array(self) -> [i32; 8] {
        [
            self.year,
            i32::from(self.month),
            i32::from(self.date),
            i32::from(self.week_day),
            i32::from(self.hours),
            i32::from(self.minutes),
            i32::from(self.seconds),
            i32::from(self.millis),
        ]
    }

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

const INVALID_UTC_BITS: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct DateCacheSlot {
    utc_bits: u64,
    fields: [i32; 8],
}

impl DateCacheSlot {
    const EMPTY: Self = Self {
        utc_bits: INVALID_UTC_BITS,
        fields: [0; 8],
    };
}

/// Two-slot per-VM calendar cache keyed by finite UTC timestamp bits for direct leaf getters.
/// Cleared on interpreter entry so host timezone changes across calls are always observed.
#[derive(Clone, Copy)]
pub(crate) struct DatePartsCache {
    slots: [DateCacheSlot; 2],
}

impl DatePartsCache {
    pub(crate) const fn empty() -> Self {
        Self {
            slots: [DateCacheSlot::EMPTY; 2],
        }
    }

    #[inline(always)]
    pub(crate) fn invalidate(&mut self) {
        self.slots[0].utc_bits = INVALID_UTC_BITS;
        self.slots[1].utc_bits = INVALID_UTC_BITS;
    }

    #[inline(always)]
    pub(crate) fn get_field(&self, utc_bits: u64, field: u32) -> Value {
        let idx = (field & 7) as usize;
        if self.slots[0].utc_bits == utc_bits {
            return Value::from_i32(self.slots[0].fields[idx]);
        }
        if self.slots[1].utc_bits == utc_bits {
            return Value::from_i32(self.slots[1].fields[idx]);
        }
        Value::EMPTY
    }

    #[inline(always)]
    pub(crate) fn store(&mut self, utc_bits: u64, fields: [i32; 8]) {
        if self.slots[0].utc_bits == utc_bits || self.slots[0].utc_bits == INVALID_UTC_BITS {
            self.slots[0] = DateCacheSlot { utc_bits, fields };
        } else if self.slots[1].utc_bits == utc_bits || self.slots[1].utc_bits == INVALID_UTC_BITS {
            self.slots[1] = DateCacheSlot { utc_bits, fields };
        } else {
            self.slots[1] = self.slots[0];
            self.slots[0] = DateCacheSlot { utc_bits, fields };
        }
    }

    #[inline(always)]
    pub(crate) fn evict(&mut self, utc_bits: u64) {
        if self.slots[0].utc_bits == utc_bits {
            self.slots[0].utc_bits = INVALID_UTC_BITS;
        } else if self.slots[1].utc_bits == utc_bits {
            self.slots[1].utc_bits = INVALID_UTC_BITS;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DateParts, DatePartsCache, parts};
    use crate::counters::{Event, total};
    use crate::host::HostHooks;
    use crate::value::Value;
    use crate::vm::Vm;
    use crate::{Engine, ErrorKind, Realm, eval_fresh};
    use core::cell::Cell;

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

    #[test]
    fn date_parts_cache_two_slots_evict_and_invalidate() {
        let mut cache = DatePartsCache::empty();
        let t0 = 0.0f64.to_bits();
        let t1 = 978_307_200_000.0f64.to_bits();
        let t2 = 1_709_214_330_123.0f64.to_bits();
        let t3 = (-1.0f64).to_bits();
        assert!(cache.get_field(t0, 0).is_empty());
        assert!(cache.get_field(f64::NAN.to_bits(), 0).is_empty());

        let a = parts(0).to_array();
        let b = parts(978_307_200_000).to_array();
        cache.store(t0, a);
        cache.store(t1, b);
        for field in 0..8u32 {
            assert_eq!(
                cache.get_field(t0, field),
                Value::from_i32(a[field as usize])
            );
            assert_eq!(
                cache.get_field(t1, field),
                Value::from_i32(b[field as usize])
            );
        }
        assert!(cache.get_field(f64::NAN.to_bits(), 0).is_empty());

        cache.evict(t0);
        assert!(cache.get_field(t0, 0).is_empty());
        for field in 0..8u32 {
            assert_eq!(
                cache.get_field(t1, field),
                Value::from_i32(b[field as usize])
            );
        }

        let c = parts(1_709_214_330_123).to_array();
        cache.store(t2, c);
        for field in 0..8u32 {
            assert_eq!(
                cache.get_field(t1, field),
                Value::from_i32(b[field as usize])
            );
            assert_eq!(
                cache.get_field(t2, field),
                Value::from_i32(c[field as usize])
            );
        }

        let d = parts(-1).to_array();
        cache.store(t3, d);
        for field in 0..8u32 {
            assert_eq!(
                cache.get_field(t3, field),
                Value::from_i32(d[field as usize])
            );
            assert_eq!(
                cache.get_field(t2, field),
                Value::from_i32(c[field as usize])
            );
        }
        assert!(cache.get_field(t1, 0).is_empty());

        cache.invalidate();
        for bits in [t0, t1, t2, t3, f64::NAN.to_bits()] {
            assert!(cache.get_field(bits, 0).is_empty());
        }
    }

    struct DstHost {
        extra_offset_ms: Cell<i32>,
        tz_calls: Cell<u32>,
    }

    impl HostHooks<Vm> for DstHost {
        fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
            self.tz_calls.set(self.tz_calls.get() + 1);
            let base = if utc_ms < 1_000_000_000_000.0 {
                3_600_000
            } else {
                7_200_000
            };
            base + self.extra_offset_ms.get()
        }
    }

    #[test]
    fn date_direct_shortcuts_handle_two_dates_dst_forwarding_and_overrides() {
        let mut realm = Realm::new().expect("realm");
        let mut host = DstHost {
            extra_offset_ms: Cell::new(0),
            tz_calls: Cell::new(0),
        };
        let eval_str = |realm: &mut Realm, host: &mut DstHost, source: &str| {
            let value = realm.eval_value(source, host).expect(source);
            let id = value.as_string().expect("string");
            realm.vm.heap.strings.to_rust_string_lossy(id)
        };

        let first = eval_str(
            &mut realm,
            &mut host,
            "var d1 = new Date(978307200000);
             var d2 = new Date(1709214330123);
             function fields(d) {
                 return [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(),
                         d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()].join(',');
             }
             fields(d1) + '|' + fields(d2) + '|' +
             [d1.getFullYear(1, 2), d1.getMonth(3), d1.getDate(4, 5), d1.getDay(6),
              d1.getHours(7), d1.getMinutes(8), d1.getSeconds(9), d1.getMilliseconds(10)].join(',') + '|' +
             [Date.prototype.getFullYear.call(d2), Date.prototype.getMonth.apply(d2, []),
              Date.prototype.getDate.call(d2), Date.prototype.getDay.apply(d2, []),
              Date.prototype.getHours.call(d2), Date.prototype.getMinutes.apply(d2, []),
              Date.prototype.getSeconds.call(d2), Date.prototype.getMilliseconds.apply(d2, [])].join(',')",
        );
        assert_eq!(
            first,
            "2001,0,1,1,1,0,0,0|2024,1,29,4,15,45,30,123|2001,0,1,1,1,0,0,0|2024,1,29,4,15,45,30,123"
        );
        assert_eq!(host.tz_calls.get(), 2);

        let second = eval_str(
            &mut realm,
            &mut host,
            "[d1.getHours(), d2.getHours(), (d2.setTime(0), d1.getHours()), [d2.getFullYear(), d2.getMonth(), d2.getDate(), d2.getDay(), d2.getHours(), d2.getMinutes(), d2.getSeconds(), d2.getMilliseconds()].join(',')].join('|')",
        );
        assert_eq!(second, "1|15|1|1970,0,1,4,1,0,0,0");
        assert_eq!(host.tz_calls.get(), 5);

        host.extra_offset_ms.set(3_600_000);
        let third = eval_str(&mut realm, &mut host, "d1.getHours() + ',' + d2.getHours()");
        assert_eq!(third, "2,2");
        assert_eq!(host.tz_calls.get(), 7);

        assert_eq!(
            eval_fresh(
                "var d = new Date(1000000000000);
                 Date.prototype.setTime.call(d, 0);
                 Date.prototype.setTime.apply(d, [86400000]);
                 [d.getTime(), d.getUTCDate(), d.getDate()].join(',')"
            )
            .expect("setTime forwarding"),
            "86400000,2,2"
        );
        assert_eq!(
            eval_fresh(
                "var d = new Date(0);
                 Date.prototype.getFullYear = function () { return 4242; };
                 Date.prototype.setTime = function () { return 99; };
                 [d.getFullYear(), d.setTime(0)].join(',')"
            )
            .expect("prototype overrides"),
            "4242,99"
        );
    }
}
