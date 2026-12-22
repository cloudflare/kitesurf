// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Timing cannot show that one property read left the fast path; an exact count can.
//! The counts are per thread because the test harness runs tests in parallel.

use core::cell::Cell;

#[derive(Clone, Copy)]
pub(crate) enum Event {
    ReadMiss,
    WriteMiss,
    SlowCall,
    Intern,
    Closure,
    StatefulFunction,
    NestedRun,
    SlowInstanceOf,
    GlobalMiss,
    ArgumentsObject,
    BuiltinCall,
    NameList,
    Buffer,
    /// The most objects that one step of marking has read since a test asked for it. Unlike the
    /// others this is no sum, so it is recorded with `raise`.
    LongestMarkStep,
}

thread_local! {
    static COUNTS: [Cell<u32>; 14] = const { [const { Cell::new(0) }; 14] };
}

pub(crate) fn count(event: Event) {
    COUNTS.with(|counts| {
        let cell = &counts[event as usize];
        cell.set(cell.get() + 1);
    });
}

pub(crate) fn raise(event: Event, count: usize) {
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    COUNTS.with(|counts| {
        let cell = &counts[event as usize];
        cell.set(cell.get().max(count));
    });
}

/// Returns the count and starts over.
/// Only needed where the largest number counts, as sums can be compared.
pub(crate) fn take(event: Event) -> u32 {
    COUNTS.with(|counts| counts[event as usize].take())
}

pub(crate) fn total(event: Event) -> u32 {
    COUNTS.with(|counts| counts[event as usize].get())
}
