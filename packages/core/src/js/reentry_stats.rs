// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Re-entry depth and chaperone counters for the V8-to-Wind bridge. A V8 callback that finds no
//! parked VM while a Wind borrow is live skipped `with_v8`, so the detector counts it.

use std::cell::Cell;

thread_local! {
    static CTX_REENTRY_DEPTH: Cell<u32> = const { Cell::new(0) };
    static CTX_REENTRY_MAX: Cell<u32> = const { Cell::new(0) };
    static CTX_UNCHAPERONED: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn stats() -> (u32, u32, u32) {
    let depth = CTX_REENTRY_DEPTH.with(Cell::get);
    let max = CTX_REENTRY_MAX.with(Cell::get);
    let unchap = CTX_UNCHAPERONED.with(Cell::get);
    (depth, max, unchap)
}

pub(crate) fn note_missing_parked_vm() {
    if CTX_REENTRY_DEPTH.with(Cell::get) > 0 {
        CTX_UNCHAPERONED.with(|cell| cell.set(cell.get().saturating_add(1)));
    }
}

/// Records entering a Wind borrow and returns the depth before this entry.
pub(crate) fn enter() -> u32 {
    CTX_REENTRY_DEPTH.with(|cell| {
        let cur = cell.get();
        let next = cur.saturating_add(1);
        cell.set(next);
        CTX_REENTRY_MAX.with(|m| {
            if next > m.get() {
                m.set(next);
            }
        });
        cur
    })
}

pub(crate) fn leave() {
    CTX_REENTRY_DEPTH.with(|cell| cell.set(cell.get().saturating_sub(1)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchaperoned_reentry_is_counted_only_under_a_live_borrow() {
        assert_eq!(stats(), (0, 0, 0));
        note_missing_parked_vm();
        assert_eq!(
            stats().2,
            0,
            "no live borrow means no unchaperoned re-entry"
        );
        assert_eq!(enter(), 0);
        note_missing_parked_vm();
        assert_eq!(stats().0, 1);
        assert_eq!(stats().1, 1);
        assert_eq!(
            stats().2,
            1,
            "the detector must notice a re-entry that skipped with_v8"
        );
        assert_eq!(enter(), 1);
        assert_eq!(stats().1, 2);
        leave();
        leave();
        assert_eq!(stats().0, 0, "the depth unwinds to nothing live");
    }
}
