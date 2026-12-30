// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heap live-byte accounting across object cells, strings, and owned buffers.

use alloc::vec::Vec;

macro_rules! counts {
    ($heap:ident: $($arena:ident)*) => {
        ::alloc::vec![$((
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
            | self.bigints.has_grown()
            | self.weak_maps.has_grown()
            | self.weak_sets.has_grown()
            | self.finalization_registries.has_grown()
            | self.promises.has_grown()
            | self.generators.has_grown()
            | self.arguments.has_grown()
            | self.stack_traces.has_grown();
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
        self.weak_maps.expect_growth();
        self.weak_sets.expect_growth();
        self.finalization_registries.expect_growth();
        self.promises.expect_growth();
        self.generators.expect_growth();
        self.arguments.expect_growth();
        self.stack_traces.expect_growth();
    }

    #[inline(always)]
    pub(crate) fn buffer_bytes(&self) -> usize {
        self.array_buffers.buffer_bytes() + self.external.buffer_bytes()
    }

    #[inline(always)]
    pub(crate) fn unmarked_bytes(&self) -> usize {
        self.external.bytes() + self.array_buffers.buffer_bytes()
    }

    /// Returns live object cell bytes, arena slots, owned buffers, shapes and the host memory
    /// that wrappers keep alive.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
            + self.strings.dynamic.held_bytes()
            + self.elements.held_bytes()
            + self.shapes.held_bytes()
            + self.buffers.bytes
            + self.dicts.held_bytes()
            + self.closures.held_bytes()
            + self.upvalues.held_bytes()
            + self.upval_lists.held_bytes()
            + self.array_buffers.held_bytes()
            + self.typed_arrays.held_bytes()
            + self.maps.held_bytes()
            + self.sets.held_bytes()
            + self.weak_maps.held_bytes()
            + self.weak_sets.held_bytes()
            + self.weak_refs.held_bytes()
            + self.finalization_registries.held_bytes()
            + self.proxies.held_bytes()
            + self.promises.held_bytes()
            + self.native_slots.held_bytes()
            + self.generators.held_bytes()
            + self.arguments.held_bytes()
            + self.stack_traces.held_bytes()
            + self.symbols.held_bytes()
            + self.bigints.held_bytes()
            + self.external.bytes()
            + self.external.wrapper_bytes()
    }

    /// Lists the arenas whose counted bytes are not those of their contents, with both numbers.
    /// Knowing only that some count is off would leave two dozen arenas to search.
    pub fn miscounted(&self) -> Vec<(&'static str, usize, usize)> {
        let mut counts = counts!(self: elements dicts closures upvalues array_buffers
            typed_arrays maps sets weak_maps weak_sets weak_refs finalization_registries proxies
            promises native_slots generators arguments stack_traces symbols bigints);
        let outside = self.recompute_buffer_bytes();
        counts.push(("buffers", self.buffers.bytes, outside));
        let external = &self.external;
        counts.push(("external", external.bytes(), external.recompute_bytes()));
        let text = self.strings.dynamic.recompute_bytes();
        counts.push(("strings", self.strings.live_bytes(), text));
        let upval_held: usize = self
            .closures
            .iter_live()
            .map(|(_, c)| size_of_val(self.upval_lists.slice(c.upvalues)))
            .sum::<usize>()
            + self.inline_upval_bytes();
        counts.push(("upval_lists", self.upval_lists.held_bytes(), upval_held));
        let live_dom = self.live_dom_nodes();
        let dom_counted = external.dom_nodes();
        if dom_counted < live_dom {
            counts.push(("dom_nodes", dom_counted, live_dom));
        }
        counts.retain(|(_, counted, held)| counted != held);
        counts
    }

    fn live_dom_nodes(&self) -> usize {
        let mut total = 0usize;
        for (page, &byte) in self.page_class.iter().enumerate().skip(1) {
            let Some(class) = super::SlabClass::from_u8(byte) else {
                continue;
            };
            let stride = class.granules_per_cell() as usize;
            let base = page << super::PAGE_SHIFT;
            let end = base + (super::PAGE_GRANULES as usize / stride) * stride;
            for g in (base..end).step_by(stride) {
                let [_, word3] = self.cells[g + 1];
                if ((word3 >> 16) & 0xFF) as u8 == super::ObjectKind::DomNode.as_u8()
                    && crate::value::ObjectId::from_raw(g as u32)
                        .is_some_and(|id| !self.is_condemned(id))
                {
                    total += 1;
                }
            }
        }
        total
    }

    fn inline_upval_bytes(&self) -> usize {
        let mut total = 0usize;
        for (page, &byte) in self.page_class.iter().enumerate().skip(1) {
            let Some(class) = super::SlabClass::from_u8(byte) else {
                continue;
            };
            let stride = class.granules_per_cell() as usize;
            let base = page << super::PAGE_SHIFT;
            let end = base + (super::PAGE_GRANULES as usize / stride) * stride;
            for g in (base..end).step_by(stride) {
                let [payload, word3] = self.cells[g + 1];
                if ((word3 >> 16) & 0xFF) as u8 == super::ObjectKind::Closure.as_u8()
                    && (word3 as u16) & super::FLAG_INLINE_UPVALS != 0
                    && let Some(id) = super::UpvalListId::from_raw(payload as u32)
                {
                    total += size_of_val(self.upval_lists.slice(id));
                }
            }
        }
        total
    }
}
