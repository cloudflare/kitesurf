// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heap live-byte accounting across object cells, strings, and owned buffers.

macro_rules! counts {
    ($heap:ident: $($arena:ident)*) => {
        vec![$((
            stringify!($arena),
            $heap.$arena.buffer_bytes(),
            $heap.$arena.recompute_bytes(),
        )),*]
    };
}

impl super::Heap {
    /// How deep the stack may be for a call in the fast path, or zero after the heap has grown. A
    /// function without a loop has no other place where it could notice that.
    #[inline(always)]
    pub(crate) fn call_limit(&self) -> usize {
        self.strings.call_limit
    }

    /// Makes the next call take a slower path, which finds out whether a collection is due. Asking
    /// too often costs little, so nobody has to add up the size of the heap for this.
    #[inline]
    pub(crate) fn ask_for_look(&mut self) {
        self.strings.call_limit = 0;
    }

    /// For everyone who adds one of these. A few of them can be as large as thousands of objects,
    /// whose cells already ask once per page.
    #[inline]
    pub(crate) fn notice_buffers(&mut self) {
        let grown = self.dicts.has_grown()
            | self.maps.has_grown()
            | self.sets.has_grown()
            | self.array_buffers.has_grown()
            | self.bigints.has_grown();
        if grown {
            self.ask_for_look();
        }
    }

    pub(super) fn expect_growth(&mut self) {
        self.strings.dynamic.expect_growth();
        self.elements.slots.expect_growth();
        self.dicts.expect_growth();
        self.maps.expect_growth();
        self.sets.expect_growth();
        self.array_buffers.expect_growth();
        self.bigints.expect_growth();
    }

    /// Returns live object cell bytes, owned buffers and the host memory that wrappers keep alive.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
            + self.strings.live_bytes()
            + self.elements.buffer_bytes()
            + self.buffers.bytes
            + self.dicts.buffer_bytes()
            + self.closures.buffer_bytes()
            + self.upvalues.buffer_bytes()
            + self.array_buffers.buffer_bytes()
            + self.typed_arrays.buffer_bytes()
            + self.maps.buffer_bytes()
            + self.sets.buffer_bytes()
            + self.weak_maps.buffer_bytes()
            + self.weak_sets.buffer_bytes()
            + self.weak_refs.buffer_bytes()
            + self.finalization_registries.buffer_bytes()
            + self.proxies.buffer_bytes()
            + self.regexps.buffer_bytes()
            + self.promises.buffer_bytes()
            + self.native_slots.buffer_bytes()
            + self.generators.buffer_bytes()
            + self.arguments.buffer_bytes()
            + self.stack_traces.buffer_bytes()
            + self.symbols.buffer_bytes()
            + self.bigints.buffer_bytes()
            + self.external.bytes()
    }

    /// Lists the arenas whose counted bytes are not those of their contents, with both numbers.
    /// Knowing only that some count is off would leave two dozen arenas to search.
    pub fn miscounted(&self) -> Vec<(&'static str, usize, usize)> {
        let mut counts = counts!(self: elements dicts closures upvalues array_buffers
            typed_arrays maps sets weak_maps weak_sets weak_refs finalization_registries proxies
            regexps promises native_slots generators arguments stack_traces symbols bigints);
        let outside = self.recompute_buffer_bytes();
        counts.push(("buffers", self.buffers.bytes, outside));
        let external = &self.external;
        counts.push(("external", external.bytes(), external.recompute_bytes()));
        let text = self.strings.dynamic.recompute_bytes();
        counts.push(("strings", self.strings.live_bytes(), text));
        counts.retain(|(_, counted, held)| counted != held);
        counts
    }
}
