// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::Cell;

/// How many fragments a layout copied, and how many times it looked at one for another reason than
/// to lay it out. A step for each cached layout or registered node of the page counts too.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Visits {
    pub(crate) copied: usize,
    pub(crate) visited: usize,
}

thread_local! {
    static VISITS: Cell<Visits> = const { Cell::new(Visits { copied: 0, visited: 0 }) };
}

pub(crate) fn copy() {
    let visits = VISITS.get();
    let copied = visits.copied + 1;
    VISITS.set(Visits { copied, ..visits });
}

pub(crate) fn visit() {
    let visits = VISITS.get();
    let visited = visits.visited + 1;
    VISITS.set(Visits { visited, ..visits });
}

/// Visit a slot, unless it is vacant.
/// Tables have those for boxes without a fragment too.
pub(crate) fn visit_some<T>(slot: Option<T>) {
    if slot.is_some() {
        visit();
    }
}

pub(crate) fn during(run: impl FnOnce()) -> Visits {
    VISITS.take();
    run();
    VISITS.take()
}
