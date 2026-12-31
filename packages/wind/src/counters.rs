// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Timing cannot show that one property read left the fast path; an exact count can.
//! The counts are per thread because the test harness runs tests in parallel.

use core::cell::Cell;
use std::thread_local;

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
    UnusualStep,
    NameList,
    Buffer,
    CodeVisit,
    DeclScan,
    RefScan,
    ElementKeyVisit,
}

thread_local! {
    static COUNTS: [Cell<u32>; 18] = const { [const { Cell::new(0) }; 18] };
}

pub(crate) fn count(event: Event) {
    COUNTS.with(|counts| {
        let cell = &counts[event as usize];
        cell.set(cell.get() + 1);
    });
}

pub(crate) fn add(event: Event, amount: u32) {
    COUNTS.with(|counts| {
        let cell = &counts[event as usize];
        cell.set(cell.get().saturating_add(amount));
    });
}

pub(crate) fn total(event: Event) -> u32 {
    COUNTS.with(|counts| counts[event as usize].get())
}
