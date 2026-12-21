// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::Cell;

thread_local! {
    static VISITS: Cell<usize> = const { Cell::new(0) };
}

/// Called for every child a box or fragment iterator yields, so a test can bound the work of a
/// layout by a count that is the same on every machine.
pub(crate) fn record() {
    VISITS.set(VISITS.get() + 1);
}

pub(crate) fn during(run: impl FnOnce()) -> usize {
    let before = VISITS.get();
    run();
    VISITS.get() - before
}
