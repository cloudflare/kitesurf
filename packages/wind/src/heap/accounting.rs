// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heap live-byte accounting across object cells, strings, and owned buffers.

impl super::Heap {
    /// Returns live object cell bytes, arena slots, owned buffers and the host memory that
    /// wrappers keep alive.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
            + self.strings.dynamic.held_bytes()
            + self.elements.held_bytes()
            + self.overflows.held_bytes()
            + self.dicts.held_bytes()
            + self.closures.held_bytes()
            + self.upvalues.held_bytes()
            + self.array_buffers.held_bytes()
            + self.typed_arrays.held_bytes()
            + self.maps.held_bytes()
            + self.sets.held_bytes()
            + self.weak_maps.held_bytes()
            + self.weak_sets.held_bytes()
            + self.weak_refs.held_bytes()
            + self.finalization_registries.held_bytes()
            + self.proxies.held_bytes()
            + self.regexps.held_bytes()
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

    /// Returns `true` when every arena's tracked buffer total matches its live slots.
    pub fn accounting_exact(&self) -> bool {
        self.elements.accounting_exact()
            && self.overflows.accounting_exact()
            && self.dicts.accounting_exact()
            && self.closures.accounting_exact()
            && self.upvalues.accounting_exact()
            && self.array_buffers.accounting_exact()
            && self.typed_arrays.accounting_exact()
            && self.maps.accounting_exact()
            && self.sets.accounting_exact()
            && self.weak_maps.accounting_exact()
            && self.weak_sets.accounting_exact()
            && self.weak_refs.accounting_exact()
            && self.finalization_registries.accounting_exact()
            && self.proxies.accounting_exact()
            && self.regexps.accounting_exact()
            && self.promises.accounting_exact()
            && self.native_slots.accounting_exact()
            && self.generators.accounting_exact()
            && self.arguments.accounting_exact()
            && self.stack_traces.accounting_exact()
            && self.symbols.accounting_exact()
            && self.bigints.accounting_exact()
            && self.external.accounting_exact()
            && self.strings.dynamic.accounting_exact()
    }
}
