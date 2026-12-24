// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Timing cannot show that one property read left the fast path; an exact count can.
//! The counts are per thread because the test harness runs tests in parallel.

use core::cell::Cell;

#[derive(Clone, Copy)]
#[cfg_attr(feature = "counters", derive(Debug))]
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
    UnusualStep,
    NameList,
    Buffer,
    CodeVisit,
}

thread_local! {
    static COUNTS: [Cell<u32>; 15] = const { [const { Cell::new(0) }; 15] };
}

pub(crate) fn count(event: Event) {
    #[cfg(feature = "counters")]
    crate::vm::statistics::event(event);
    COUNTS.with(|counts| {
        let cell = &counts[event as usize];
        cell.set(cell.get() + 1);
    });
}

#[cfg(test)]
pub(crate) fn total(event: Event) -> u32 {
    COUNTS.with(|counts| counts[event as usize].get())
}
