// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::Cell;

thread_local! {
    static STEPS: Cell<usize> = const { Cell::new(0) };
}

/// Called for every step of a lookup or walk that a page can make long, so a test can bound the
/// work of a layout or a query by a count that is the same on every machine.
pub(crate) fn record() {
    STEPS.set(STEPS.get() + 1);
}

pub(crate) fn during(run: impl FnOnce()) -> usize {
    let before = STEPS.get();
    run();
    STEPS.get() - before
}

mod tests;
